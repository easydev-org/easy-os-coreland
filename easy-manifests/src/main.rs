//! easy-manifests — builds a boot manifest (`EASYSVM2`) from either:
//!   * **Nickel** system configuration (`*.ncl`) evaluated directly in-process
//!     with `nickel-lang-core` — declarative, lazy, typed, importable — which
//!     names services and their overrides (deps/resources/restart/argv/env/...);
//!   * server **ELF binaries** scanned for their embedded declarative record
//!     (`.easy_svc_meta`, `EASYMET2`), auto-discovering every server.
//!
//! No intermediate JSON file is required: Nickel values are deserialized
//! straight into the Rust `SystemCfg` structs, then merged with the per-ELF
//! declarations and encoded into `EASYSVM2`.
//!
//! Usage:
//!   easy-manifests OUT.bin --nickel system.ncl ELF_OR_DIR...
//!   easy-manifests OUT.bin ELF_OR_DIR...
//!   easy-manifests --check system.ncl ELF_OR_DIR...

use serde::Deserialize;
use easy_svc::meta::META_MAGIC;

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct SystemCfg {
    #[serde(default)]
    generation: u64,
    #[serde(default)]
    services: Vec<SvcOverride>,
}

/// Per-service override in the Nickel config. Only fields present in the
/// config override the server's own declared defaults.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SvcOverride {
    name: String,
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    deps: Option<Vec<String>>,
    #[serde(default)]
    argv: Option<Vec<String>>,
    #[serde(default)]
    env: Option<Vec<String>>,
    #[serde(default)]
    flags: Option<Vec<String>>,
    #[serde(default)]
    sc_budget: Option<u64>,
    #[serde(default)]
    sc_period: Option<u64>,
    #[serde(default)]
    priority: Option<u8>,
    #[serde(default)]
    restart: Option<String>,
}

fn parse_meta(blob: &[u8]) -> Option<(Vec<u8>, u32, Vec<u8>, Vec<u8>, u32, Vec<u64>, Vec<u8>, Vec<u8>, u64, u64, u8, u8)> {
    let g64 = |o: usize| -> Option<u64> {
        if o + 8 > blob.len() { return None; }
        Some(u64::from_le_bytes(blob[o..o + 8].try_into().unwrap()))
    };
    if g64(0)? != META_MAGIC { return None; }
    let _flags = g64(8)? as u32;
    let provides = g64(16)? as u32;
    let sc_budget = g64(24)?;
    let sc_period = g64(32)?;
    let priority = g64(40)? as u8;
    let restart = g64(48)? as u8;
    let mut p = 56usize;
    let read_bytes = |p: &mut usize| -> Option<Vec<u8>> {
        let len = g64(*p)? as usize;
        *p += 8;
        if *p + len > blob.len() { return None; }
        let v = blob[*p..*p + len].to_vec();
        *p = (*p + len + 7) & !7;
        Some(v)
    };
    let name = read_bytes(&mut p)?;
    let version = read_bytes(&mut p)?;
    let deps = read_bytes(&mut p)?;
    let argv = read_bytes(&mut p)?;
    let env = read_bytes(&mut p)?;
    let n = g64(p)? as usize;
    p += 8;
    let mut reqs = Vec::with_capacity(n);
    for _ in 0..n { reqs.push(g64(p)?); p += 8; }
    Some((name, _flags, argv, env, provides, reqs, version, deps, sc_budget, sc_period, priority, restart))
}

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

fn flags_from(cfg: &SvcOverride) -> u32 {
    let mut f = 0u32;
    if let Some(list) = &cfg.flags {
        for s in list {
            match s.as_str() {
                "persist" => f |= easy_svc::manifest::FLAG_PERSIST,
                _ => {}
            }
        }
    }
    f
}

fn restart_code(s: &str) -> u8 {
    match s { "never" => easy_svc::service::RESTART_NEVER,
              "always" => easy_svc::service::RESTART_ALWAYS,
              _ => easy_svc::service::RESTART_ON_FAULT }
}

fn split_nul(s: &[u8]) -> Vec<Vec<u8>> {
    s.split(|&c| c == 0).filter(|t| !t.is_empty()).map(|t| t.to_vec()).collect()
}

fn nul_join(items: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    for t in items { out.extend_from_slice(t); out.push(0); }
    out
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        eprintln!("usage: easy-manifests OUT.bin [--nickel CFG.ncl] [--check] ELF_OR_DIR...");
        std::process::exit(2);
    }
    let out_path = args[0].clone();
    let mut nickel_path: Option<String> = None;
    let mut check_only = false;
    let mut rest: Vec<String> = Vec::new();
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--nickel" && i + 1 < args.len() {
            nickel_path = Some(args[i + 1].clone());
            i += 2;
        } else if args[i] == "--check" {
            check_only = true; i += 1;
        } else if args[i] == "--out" && i + 1 < args.len() {
            i += 2; // alias handled by positional OUT anyway
        } else { rest.push(args[i].clone()); i += 1; }
    }
    // 1) Evaluate the Nickel system config directly into Rust structs.
    let mut cfg = SystemCfg::default();
    if let Some(path) = &nickel_path {
        match nickel_lang_core::deserialize::from_path::<SystemCfg>(path) {
            Ok(c) => cfg = c,
            Err(e) => {
                eprintln!("easy-manifests: nickel config error: {:?}", e);
                std::process::exit(1);
            }
        }
    }
    // 2) Discover servers from ELFs (embedded EASYMET2).
    struct Found {
        name: Vec<u8>,
        version: Vec<u8>,
        deps: Vec<u8>,
        argv: Vec<u8>,
        env: Vec<u8>,
        provides: u32,
        reqs: Vec<u64>,
        sc_budget: u64,
        sc_period: u64,
        priority: u8,
        restart: u8,
        entry: u64,
        image: Vec<u8>,
        hash: u64,
    }
    let mut found: Vec<Found> = Vec::new();
    for path in collect_inputs(&rest) {
        let elf = match std::fs::read(&path) { Ok(v) => v, Err(_) => continue };
        let (off, size) = match find_section(&elf, ".easy_svc_meta") { Some(v) => v, None => continue };
        let (name, _flags, argv, env, provides, reqs, version, deps, sc_budget, sc_period, priority, restart) =
            match parse_meta(&elf[off..off + size]) { Some(v) => v, None => { eprintln!("easy-manifests: bad meta in {}", path); continue; } };
        let entry = u64::from_le_bytes(elf[24..32].try_into().unwrap());
        // FNV-1a 64 content hash of the image (content addressing).
        let mut hash: u64 = 0xcbf29ce484222325;
        for &b in &elf { hash ^= b as u64; hash = hash.wrapping_mul(0x100000001b3); }
        found.push(Found { name, version, deps: nul_join(&split_nul(&deps)), argv, env, provides, reqs,
            sc_budget, sc_period, priority, restart, entry, image: elf, hash });
    }
    // 3) Merge Nickel overrides into discovered servers; drop disabled;
    //    services present only in the config are appended (no ELF).
    struct OwnedSpec {
        name: Vec<u8>, version: Vec<u8>, deps: Vec<u8>, argv: Vec<u8>, env: Vec<u8>,
        flags: u32, entry: u64, caps: Vec<u64>, provides: u32,
        sc_budget: u64, sc_period: u64, priority: u8, restart: u8,
        hash: u64, image: Vec<u8>,
    }
    let mut owned: Vec<OwnedSpec> = Vec::new();
    let use_cfg = !cfg.services.is_empty();
    if use_cfg {
        for ov in &cfg.services {
            if ov.enabled == Some(false) { continue; }
            let name = ov.name.as_bytes();
            let base = found.iter().find(|f| f.name == name);
            let mut o = match base {
                Some(f) => OwnedSpec {
                    name: f.name.clone(), version: f.version.clone(), deps: f.deps.clone(),
                    argv: f.argv.clone(), env: f.env.clone(), flags: 0, entry: f.entry, caps: f.reqs.clone(),
                    provides: f.provides, sc_budget: f.sc_budget, sc_period: f.sc_period,
                    priority: f.priority, restart: f.restart, hash: f.hash, image: f.image.clone(),
                },
                None => OwnedSpec {
                    name: name.to_vec(), version: b"0.1.0".to_vec(), deps: Vec::new(),
                    argv: Vec::new(), env: Vec::new(), flags: 0, entry: 0, caps: Vec::new(), provides: 0,
                    sc_budget: 0, sc_period: 0, priority: 0,
                    restart: easy_svc::service::RESTART_ON_FAULT, hash: 0, image: Vec::new(),
                },
            };
            if let Some(v) = &ov.version { o.version = v.as_bytes().to_vec(); }
            if let Some(d) = &ov.deps {
                let v: Vec<Vec<u8>> = d.iter().map(|s| s.as_bytes().to_vec()).collect();
                o.deps = nul_join(&v);
            }
            if let Some(a) = &ov.argv {
                let v: Vec<Vec<u8>> = a.iter().map(|s| s.as_bytes().to_vec()).collect();
                o.argv = nul_join(&v);
            }
            if let Some(e) = &ov.env {
                let v: Vec<Vec<u8>> = e.iter().map(|s| s.as_bytes().to_vec()).collect();
                o.env = nul_join(&v);
            }
            o.flags |= flags_from(ov);
            if let Some(b) = ov.sc_budget { o.sc_budget = b; }
            if let Some(p) = ov.sc_period { o.sc_period = p; }
            if let Some(p) = ov.priority { o.priority = p; }
            if let Some(r) = &ov.restart { o.restart = restart_code(r); }
            owned.push(o);
        }
    }
    if !use_cfg {
        for f in &found {
            owned.push(OwnedSpec {
                name: f.name.clone(), version: f.version.clone(), deps: f.deps.clone(),
                argv: f.argv.clone(), env: f.env.clone(), flags: 0, entry: f.entry, caps: f.reqs.clone(),
                provides: f.provides, sc_budget: f.sc_budget, sc_period: f.sc_period,
                priority: f.priority, restart: f.restart, hash: f.hash, image: f.image.clone(),
            });
        }
    }
    let specs: Vec<easy_svc::manifest::ServiceSpec> = owned.iter().map(|o| {
        easy_svc::manifest::ServiceSpec {
            name: &o.name, version: &o.version, deps: &o.deps, flags: o.flags, entry: o.entry,
            argv: &o.argv, env: &o.env, caps: &o.caps, provides: o.provides, sc_budget: o.sc_budget,
            sc_period: o.sc_period, priority: o.priority, restart: o.restart, image_hash: o.hash,
        }
    }).collect();
    // 3b) Dependency + capability validation (before encoding).
    {
        let mut err = false;
        let names: Vec<String> = owned.iter().map(|o| String::from_utf8_lossy(&o.name).to_string()).collect();
        let mut provided: [bool; 32] = [false; 32];
        for o in &owned {
            for k in 0..32usize { if o.provides & (1 << k) != 0 { provided[k] = true; } }
        }
        for (i, o) in owned.iter().enumerate() {
            // deps must exist in the manifest (dependency order is enforced)
            for d in o.deps.split(|&c| c == 0).filter(|x| !x.is_empty()) {
                let dn = String::from_utf8_lossy(d).to_string();
                match names.iter().position(|n| *n == dn) {
                    None => { eprintln!("easy-manifests: {} depends on unknown service '{}'", names[i], dn); err = true; }
                    Some(j) if j >= i => {
                        if names[j] == names[i] { eprintln!("easy-manifests: service '{}' depends on itself", names[i]); }
                        else { eprintln!("easy-manifests: '{}' must be listed before its dependent '{}'", dn, names[i]); }
                        err = true;
                    }
                    _ => {}
                }
            }
            // interface requirements must have a provider in the manifest
            for &c in &o.caps {
                if c & easy_svc::service::CAP_IF_KIND != 0 {
                    let kind = (c & 0xffff) as usize;
                    if kind < 32 && !provided[kind] {
                        eprintln!("easy-manifests: '{}' requires interface {} but no service provides it",
                            names[i], kind);
                        err = true;
                    }
                }
            }
            if o.image.is_empty() && o.entry == 0 {
                eprintln!("easy-manifests: warning: '{}' has no ELF image (declaration only)", names[i]);
            }
        }
        if err { std::process::exit(1); }
    }
    if check_only {
        eprintln!("easy-manifests: check OK ({} services, generation {})", specs.len(), cfg.generation);
        return;
    }
    // 4) Encode EASYSVM2 + place images.
    let n = specs.len();
    let mut buf = vec![0u8; 64 << 20];
    let mut end = easy_svc::manifest::build_v2(&mut buf, &specs, cfg.generation).expect("manifest build");
    for i in 0..n {
        if owned[i].image.is_empty() { continue; }
        end = easy_svc::manifest::place_image(&mut buf, end, i, &owned[i].image).expect("place_image");
    }
    std::fs::write(&out_path, &buf[..end]).unwrap();
    eprintln!("easy-manifests: {} services, generation {} -> {} ({} bytes)",
        n, cfg.generation, out_path, end);
    for i in 0..n {
        eprintln!("  {} ({} bytes, hash=0x{:016x}, provides=0x{:x}, caps={}, deps=[{}])",
            String::from_utf8_lossy(&owned[i].name), owned[i].image.len(),
            specs[i].image_hash, specs[i].provides, specs[i].caps.len(),
            owned[i].deps.split(|&c| c == 0).filter(|x| !x.is_empty())
                .map(|x| String::from_utf8_lossy(x).to_string()).collect::<Vec<_>>().join(","));
    }
}
