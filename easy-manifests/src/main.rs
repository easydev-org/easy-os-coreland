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
    kind: Option<String>,
    /// Declared options after `service.ncl`'s `apply` merged defaults and
    /// overrides (kept for introspection/validation; env/argv are already
    /// derived from them by the Nickel declaration).
    #[serde(default)]
    options: Option<std::collections::BTreeMap<String, serde_json::Value>>,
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
    /// Interfaces provided by the service (from `service.ncl`).
    #[serde(default)]
    provides: Option<Vec<ProvideDecl>>,
    /// Capability requirements declared by `service.ncl`.
    #[serde(default)]
    requires: Option<Vec<RequireDecl>>,
}

#[derive(Debug, Deserialize)]
struct ProvideDecl {
    kind: u16,
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RequireDecl {
    kind: String,
    #[serde(default)]
    kind_id: Option<u16>,
    /// Optional interface requirement: no error when no provider exists, and
    /// init installs a null cap (0) in the startup slot (issue #27).
    #[serde(default)]
    optional: bool,
    /// Physical base address of a device untyped (MMIO window); seL4 BootInfo
    /// device untyped order is not an ABI guarantee, so selection is always
    /// by physical address (never by ordinal).
    #[serde(default)]
    base: Option<u64>,
    /// Virtio device id: select the virtio-mmio device untyped by scanning
    /// from `base` for this DeviceID.
    #[serde(default)]
    device_id: Option<u8>,
    #[serde(default)]
    bits: Option<u8>,
    #[serde(default)]
    word: Option<u64>,
}

fn provides_mask_of(decls: &[ProvideDecl]) -> u32 {
    let mut m = 0u32;
    for d in decls { if d.kind < 32 { m |= 1u32 << d.kind; } }
    m
}

fn require_word(d: &RequireDecl) -> Result<u64, String> {
    use easy_svc::service::*;
    match d.kind.as_str() {
        "own_ep" | "own_endpoint" => Ok(CAP_OWN_EP),
        "own_reply" => Ok(CAP_OWN_REPLY),
        "interface" => d.kind_id.map(|k| {
            let w = CAP_IF_KIND | k as u64;
            if d.optional { w | CAP_IF_OPTIONAL } else { w }
        }).ok_or_else(|| "require 'interface' needs kind_id".to_string()),
        "device_untyped" => {
            if let Some(id) = d.device_id {
                let base = d.base.unwrap_or(0xfeb0_0000) & CAP_DEV_VIRTIO_BASE_MASK;
                Ok(CAP_DEV_VIRTIO | (((id as u64) & CAP_DEV_VIRTIO_ID_MASK) << 48) | base)
            } else if let Some(base) = d.base {
                Ok(CAP_DEV_BASE | (base & CAP_DEV_BASE_MASK))
            } else {
                Err("require 'device_untyped' needs device_id or base (index selection was removed)".to_string())
            }
        }
        "alloc_frame" => d.bits.map(|b| CAP_ALLOC_FRAME | b as u64)
            .ok_or_else(|| "require 'alloc_frame' needs bits".to_string()),
        "untyped" => d.bits.map(|b| CAP_UNTYPED | b as u64)
            .ok_or_else(|| "require 'untyped' needs bits".to_string()),
        "dma_untyped" | "dma" => d.bits.map(|b| CAP_DMA_UNTYPED | b as u64)
            .ok_or_else(|| "require 'dma_untyped' needs bits".to_string()),
        "io_space" | "iospace" | "ios" => Ok(CAP_IO_SPACE),
        "raw" => d.word.ok_or_else(|| "require 'raw' needs word".to_string()),
        other => Err(format!("unknown require kind '{}'", other)),
    }
}

fn requires_words(decls: &[RequireDecl]) -> Result<Vec<u64>, String> {
    let mut out = Vec::with_capacity(decls.len());
    for d in decls { out.push(require_word(d)?); }
    Ok(out)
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


/// Evaluate a repository `service.ncl` with its defaults (`apply {}`).
/// The declaration is self-describing: name, version, provides, requires,
/// options and the env/argv derived from those options.
fn eval_service_ncl(path: &std::path::Path) -> Result<SvcOverride, String> {
    let abs = std::fs::canonicalize(path).map_err(|e| format!("{}: {}", path.display(), e))?;
    let esc = abs.to_string_lossy().replace('\\', "\\\\").replace('"', "\\\"");
    let src = format!("let s = import \"{}\" in s.apply {{}}", esc);
    nickel_lang_core::deserialize::from_str::<SvcOverride>(&src)
        .map_err(|e| format!("{}: {:?}", path.display(), e))
}

/// Auto-discover `service.ncl` files below `dir` (one level: `<dir>/service.ncl`
/// or `<dir>/<repo>/service.ncl`), so manifests can pull them automatically.
fn discover_service_ncls(dir: &std::path::Path) -> Vec<(String, SvcOverride)> {
    let mut out = Vec::new();
    let mut try_one = |p: std::path::PathBuf| {
        if let Ok(d) = eval_service_ncl(&p) {
            out.push((d.name.clone(), d));
        }
    };
    let direct = dir.join("service.ncl");
    if direct.is_file() { try_one(direct); }
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let sub = e.path();
            if sub.is_dir() {
                let p = sub.join("service.ncl");
                if p.is_file() { try_one(p); }
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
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


fn decl_words(d: &SvcOverride) -> Result<(u32, Vec<u64>), String> {
    let prov = d.provides.as_deref().map(provides_mask_of).unwrap_or(0);
    let caps = match &d.requires {
        Some(r) => requires_words(r)?,
        None => Vec::new(),
    };
    Ok((prov, caps))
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

struct OwnedSpec {
    name: Vec<u8>, version: Vec<u8>, deps: Vec<u8>, argv: Vec<u8>, env: Vec<u8>,
    flags: u32, entry: u64, caps: Vec<u64>, provides: u32,
    sc_budget: u64, sc_period: u64, priority: u8, restart: u8,
    hash: u64, image: Vec<u8>,
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        eprintln!("usage: easy-manifests OUT.bin [--nickel CFG.ncl] [--check] ELF_OR_DIR...");
        std::process::exit(2);
    }
    let out_path = args[0].clone();
    let mut nickel_path: Option<String> = None;
    let mut next_nickel: Option<String> = None;
    let mut disk_path: Option<String> = None;
    let mut want_switch = false;
    let mut disk_blocks: u32 = 3072;
    let mut rootfs_path: Option<String> = None;
    let mut rootfs_service: String = "imagefsd".to_string();
    let mut extra_ncl: Vec<String> = Vec::new();
    let mut check_only = false;
    let mut zone_env: Option<String> = None;
    let mut rest: Vec<String> = Vec::new();
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--nickel" && i + 1 < args.len() {
            nickel_path = Some(args[i + 1].clone());
            i += 2;
        } else if args[i] == "--next-nickel" && i + 1 < args.len() {
            next_nickel = Some(args[i + 1].clone());
            i += 2;
        } else if args[i] == "--zone-env" && i + 1 < args.len() {
            // ZONE_PLAN for the `zoned` service: either the literal line
            // (as printed by `easy-os-zone zone-plan --zone-env`) or
            // `@FILE` with that line in a file.
            let v = args[i + 1].clone();
            let line = if let Some(path) = v.strip_prefix('@') {
                std::fs::read_to_string(path).unwrap_or_else(|e| { eprintln!("easy-manifests: --zone-env {}: {}", path, e); std::process::exit(1); })
            } else { v };
            let line = line.trim();
            zone_env = Some(if line.starts_with("ZONE_PLAN=") { line.to_string() } else { format!("ZONE_PLAN={}", line) });
            i += 2;
        } else if args[i] == "--disk" && i + 1 < args.len() {
            disk_path = Some(args[i + 1].clone());
            i += 2;
        } else if args[i] == "--disk-blocks" && i + 1 < args.len() {
            disk_blocks = args[i + 1].parse().unwrap_or(3072);
            i += 2;
        } else if args[i] == "--rootfs" && i + 1 < args.len() {
            rootfs_path = Some(args[i + 1].clone());
            i += 2;
        } else if args[i] == "--rootfs-service" && i + 1 < args.len() {
            rootfs_service = args[i + 1].clone();
            i += 2;
        } else if args[i] == "--payload" {
            eprintln!("easy-manifests: --payload is removed; boot from a disk image (--disk)");
            std::process::exit(2);
        } else if args[i] == "--switch" {
            want_switch = true; i += 1;
        } else if args[i] == "--service" && i + 1 < args.len() {
            extra_ncl.push(args[i + 1].clone());
            i += 2;
        } else if args[i] == "--check" {
            check_only = true; i += 1;
        } else if args[i] == "--out" && i + 1 < args.len() {
            i += 2; // alias handled by positional OUT anyway
        } else { rest.push(args[i].clone()); i += 1; }
    }
    // Optional external rootfs blob (disk-backed, never embedded in an ELF):
    // hash + length are recorded in the manifest v3 record of `rootfs_service`;
    // the bytes go into the disk content store, and the service reads them on
    // demand through the store server (IF_STORE).
    let rootfs_info: Option<(String, u64, u64)> = match &rootfs_path {
        Some(p) => match std::fs::File::open(p) {
            Ok(mut f) => {
                use std::io::Read;
                let mut h: u64 = 0xcbf29ce484222325;
                let mut len: u64 = 0;
                let mut buf = vec![0u8; 1 << 20];
                loop {
                    match f.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            for &b in &buf[..n] { h ^= b as u64; h = h.wrapping_mul(0x100000001b3); }
                            len += n as u64;
                        }
                        Err(_) => { eprintln!("easy-manifests: rootfs read failed"); std::process::exit(1); }
                    }
                }
                eprintln!("easy-manifests: rootfs {} ({} bytes, hash=0x{:016x}) for service '{}'",
                    p, len, h, rootfs_service);
                Some((rootfs_service.clone(), h, len))
            }
            Err(e) => { eprintln!("easy-manifests: rootfs open failed: {}", e); std::process::exit(1); }
        },
        None => None,
    };
    let rootfs_hash_for = |name: &[u8]| -> (u64, u64) {
        match &rootfs_info {
            Some((svc, h, l)) if svc.as_bytes() == name => (*h, *l),
            _ => (0, 0),
        }
    };

    // 1b) Auto-pull repository `service.ncl` declarations from the input
    //     directories (and any explicit --service files).
    let mut declared: std::collections::BTreeMap<String, SvcOverride> = std::collections::BTreeMap::new();
    let mut ncl_dirs: Vec<std::path::PathBuf> = rest.iter()
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_dir())
        .collect();
    for p in &rest {
        let path = std::path::Path::new(p);
        if path.is_file() && path.file_name().and_then(|s| s.to_str()) == Some("service.ncl") {
            ncl_dirs.push(path.parent().unwrap_or(path).to_path_buf());
        }
    }
    ncl_dirs.sort(); ncl_dirs.dedup();
    for d in &ncl_dirs {
        for (name, decl) in discover_service_ncls(d) {
            declared.insert(name, decl);
        }
    }
    for f in &extra_ncl {
        match eval_service_ncl(std::path::Path::new(f)) {
            Ok(d) => { declared.insert(d.name.clone(), d); }
            Err(e) => { eprintln!("easy-manifests: service.ncl error: {}", e); std::process::exit(1); }
        }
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
        flags: u32,
        entry: u64,
        image: Vec<u8>,
        hash: u64,
    }
    let mut found: Vec<Found> = Vec::new();
    for path in collect_inputs(&rest) {
        let elf = match std::fs::read(&path) { Ok(v) => v, Err(_) => continue };
        let (off, size) = match find_section(&elf, ".easy_svc_meta") { Some(v) => v, None => continue };
        let (name, meta_flags, argv, env, provides, reqs, version, deps, sc_budget, sc_period, priority, restart) =
            match parse_meta(&elf[off..off + size]) { Some(v) => v, None => { eprintln!("easy-manifests: bad meta in {}", path); continue; } };
        let _ = meta_flags;
        let entry = u64::from_le_bytes(elf[24..32].try_into().unwrap());
        // FNV-1a 64 content hash of the image (content addressing).
        let mut hash: u64 = 0xcbf29ce484222325;
        for &b in &elf { hash ^= b as u64; hash = hash.wrapping_mul(0x100000001b3); }
        found.push(Found { name, version, deps: nul_join(&split_nul(&deps)), argv, env, provides, reqs,
            sc_budget, sc_period, priority, restart, flags: meta_flags, entry, image: elf, hash });
    }
    // 3) Merge Nickel overrides into discovered servers; drop disabled;
    //    services present only in the config are appended (no ELF).
    let mut owned: Vec<OwnedSpec> = Vec::new();
    let use_cfg = !cfg.services.is_empty();
    if use_cfg {
        for ov in &cfg.services {
            if ov.enabled == Some(false) { continue; }
            let name = ov.name.as_bytes();
            let base = found.iter().find(|f| f.name == name);
            let decl = declared.get(&ov.name);
            let mut o = match base {
                Some(f) => OwnedSpec {
                    name: f.name.clone(), version: f.version.clone(), deps: f.deps.clone(),
                    argv: f.argv.clone(), env: f.env.clone(), flags: f.flags, entry: f.entry, caps: f.reqs.clone(),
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
            // A service.ncl declaration is authoritative for the declaration
            // fields (version/provides/requires/env/argv/options/resources);
            // explicit per-service overrides below still win.
            if let Some(d) = decl {
                let from_decl = decl_words(d);
                match from_decl {
                    Ok((prov, words)) => { o.provides = prov; o.caps = words; }
                    Err(e) => { eprintln!("easy-manifests: {}: bad requires: {}", ov.name, e); std::process::exit(1); }
                }
                if let Some(v) = &d.version { o.version = v.as_bytes().to_vec(); }
                if let Some(e) = &d.env { o.env = nul_join(&e.iter().map(|s| s.as_bytes().to_vec()).collect::<Vec<_>>()); }
                if let Some(a) = &d.argv { o.argv = nul_join(&a.iter().map(|s| s.as_bytes().to_vec()).collect::<Vec<_>>()); }
                if let Some(dd) = &d.deps { o.deps = nul_join(&dd.iter().map(|s| s.as_bytes().to_vec()).collect::<Vec<_>>()); }
                o.flags |= flags_from(d);
                if let Some(b) = d.sc_budget { if b != 0 { o.sc_budget = b; } }
                if let Some(p) = d.sc_period { if p != 0 { o.sc_period = p; } }
                if let Some(p) = d.priority { if p != 0 { o.priority = p; } }
                if let Some(r) = &d.restart { o.restart = restart_code(r); }
            }
            // The record produced by `service.ncl`'s `apply` carries its own
            // provides/requires; apply it before the explicit overrides.
            if ov.provides.is_some() || ov.requires.is_some() {
                let prov = ov.provides.as_deref().map(provides_mask_of);
                let caps = match &ov.requires {
                    Some(r) => match requires_words(r) {
                        Ok(w) => Some(w),
                        Err(e) => { eprintln!("easy-manifests: {}: bad requires: {}", ov.name, e); std::process::exit(1); }
                    },
                    None => None,
                };
                if let Some(pr) = prov { o.provides = pr; }
                if let Some(c) = caps { o.caps = c; }
                if let Some(v) = &ov.version { o.version = v.as_bytes().to_vec(); }
                if let Some(e) = &ov.env { o.env = nul_join(&e.iter().map(|s| s.as_bytes().to_vec()).collect::<Vec<_>>()); }
                if let Some(a) = &ov.argv { o.argv = nul_join(&a.iter().map(|s| s.as_bytes().to_vec()).collect::<Vec<_>>()); }
                if let Some(dd) = &ov.deps { o.deps = nul_join(&dd.iter().map(|s| s.as_bytes().to_vec()).collect::<Vec<_>>()); }
                o.flags |= flags_from(ov);
                if let Some(b) = ov.sc_budget { if b != 0 { o.sc_budget = b; } }
                if let Some(pp) = ov.sc_period { if pp != 0 { o.sc_period = pp; } }
                if let Some(pp) = ov.priority { if pp != 0 { o.priority = pp; } }
                if let Some(r) = &ov.restart { o.restart = restart_code(r); }
            }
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
            let dname = String::from_utf8_lossy(&f.name).to_string();
            let decl = declared.get(&dname);
            let mut o = OwnedSpec {
                name: f.name.clone(), version: f.version.clone(), deps: f.deps.clone(),
                argv: f.argv.clone(), env: f.env.clone(), flags: f.flags, entry: f.entry, caps: f.reqs.clone(),
                provides: f.provides, sc_budget: f.sc_budget, sc_period: f.sc_period,
                priority: f.priority, restart: f.restart, hash: f.hash, image: f.image.clone(),
            };
            if let Some(d) = decl {
                if d.enabled == Some(false) { continue; }
                if let Some(dd) = &d.deps { o.deps = nul_join(&dd.iter().map(|s| s.as_bytes().to_vec()).collect::<Vec<_>>()); }
                if let Some(e) = &d.env { o.env = nul_join(&e.iter().map(|s| s.as_bytes().to_vec()).collect::<Vec<_>>()); }
                if let Some(a) = &d.argv { o.argv = nul_join(&a.iter().map(|s| s.as_bytes().to_vec()).collect::<Vec<_>>()); }
                o.flags |= flags_from(d);
                if let Some(b) = d.sc_budget { if b != 0 { o.sc_budget = b; } }
                if let Some(p) = d.sc_period { if p != 0 { o.sc_period = p; } }
                if let Some(p) = d.priority { if p != 0 { o.priority = p; } }
                if let Some(r) = &d.restart { o.restart = restart_code(r); }
            }
            owned.push(o);
        }
    }
    // 3a2) Consistency check between service.ncl declarations and the ELF's
    //      embedded `.easy_svc_meta` (single source check, --check enforces).
    {
        for (dname, d) in &declared {
            let f = match found.iter().find(|f| f.name == dname.as_bytes()) { Some(f) => f, None => continue };
            let mut diffs: Vec<String> = Vec::new();
            if let Ok((prov, caps)) = decl_words(d) {
                if d.provides.is_some() && prov != f.provides {
                    diffs.push(format!("provides 0x{:x} != meta 0x{:x}", prov, f.provides));
                }
                if d.requires.is_some() && caps != f.reqs {
                    diffs.push(format!("requires {:?} != meta {:?}", caps, f.reqs));
                }
            }
            if let Some(v) = &d.version {
                if v.as_bytes() != f.version.as_slice() {
                    diffs.push(format!("version '{}' != meta '{}'", v, String::from_utf8_lossy(&f.version)));
                }
            }
            if !diffs.is_empty() {
                eprintln!("easy-manifests: service.ncl mismatch for '{}': {}", dname, diffs.join("; "));
                if check_only { std::process::exit(1); }
            }
        }
    }
    // `--zone-env`: inject the ZONE_PLAN startup env into the `zoned`
    // service (the easy-os-zone zone plan, applied by zoned at boot) before
    // the manifest records are built.
    if let Some(line) = &zone_env {
        let mut hit = false;
        for o in owned.iter_mut() {
            if o.name == b"zoned" {
                // Drop an existing ZONE_PLAN= entry (ncl env) so the CLI
                // value is the single source; keep the other env entries.
                let mut v: Vec<u8> = Vec::new();
                for e in o.env.split(|&c| c == 0) {
                    if e.is_empty() || e.starts_with(b"ZONE_PLAN=") { continue; }
                    v.extend_from_slice(e);
                    v.push(0);
                }
                v.extend_from_slice(line.as_bytes());
                v.push(0);
                o.env = v;
                hit = true;
            }
        }
        if !hit { eprintln!("easy-manifests: warning: --zone-env given but no 'zoned' service in the manifest"); }
    }
    let specs: Vec<easy_svc::manifest::ServiceSpec> = owned.iter().map(|o| {
        easy_svc::manifest::ServiceSpec {
            name: &o.name, version: &o.version, deps: &o.deps, flags: o.flags, entry: o.entry,
            argv: &o.argv, env: &o.env, caps: &o.caps, provides: o.provides, sc_budget: o.sc_budget,
            sc_period: o.sc_period, priority: o.priority, restart: o.restart, image_hash: o.hash,
            image_len: o.image.len() as u64,
            rootfs_hash: rootfs_hash_for(&o.name).0, rootfs_len: rootfs_hash_for(&o.name).1,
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
            // interface requirements must have a provider in the manifest;
            // IF_INIT_CTL (12) is always provided by the root task `init`
            // (its control endpoint, see easy_svc::initctl).
            for &c in &o.caps {
                if c & easy_svc::service::CAP_IF_KIND != 0
                    && c & easy_svc::service::CAP_IF_OPTIONAL == 0
                {
                    let kind = (c & 0xffff) as usize;
                    let root_provided = kind == easy_svc::proto::IF_INIT_CTL as usize;
                    if kind < 32 && !provided[kind] && !root_provided {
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
    // 4) Encode EASYSVM2. When emitting a boot disk the ELF images live in the
    //    disk content store keyed by image_hash, so the manifest only records
    //    their hash/length. Without a disk (host-side manifest inspection)
    //    the images are still embedded after the manifest.
    let n = specs.len();
    let mut buf = vec![0u8; 64 << 20];
    let mut end = easy_svc::manifest::build_v3(&mut buf, &specs, cfg.generation).expect("manifest build");
    if disk_path.is_none() {
        for i in 0..n {
            if owned[i].image.is_empty() { continue; }
            end = easy_svc::manifest::place_image(&mut buf, end, i, &owned[i].image).expect("place_image");
        }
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
    // 5) Optional: emit a bootable three-region disk image (`--disk OUT.img`):
    //    boot region with the active manifest in its A/B slot + `current`
    //    pointer, content store holding every ELF keyed by image_hash, and a
    //    writable data region. With `--next-nickel CFG2.ncl`, the next
    //    generation's manifest is staged into the inactive slot (not current).
    if let Some(dp) = &disk_path {
        // Disk image written directly to the file (no in-RAM copy of the whole
        // disk): supports multi-GB rootfs blobs limited only by the filesystem.
        let rootfs_blocks: u64 = match &rootfs_info {
            Some((_, _, len)) => (*len + easy_svc::store::BLOCK as u64 - 1) / easy_svc::store::BLOCK as u64,
            None => 0,
        };
        let image_blocks: u64 = owned.iter()
            .map(|o| ((o.image.len() as u64) + easy_svc::store::BLOCK as u64 - 1) / easy_svc::store::BLOCK as u64)
            .sum::<u64>() + rootfs_blocks;
        if image_blocks + 1024 > u32::MAX as u64 {
            eprintln!("easy-manifests: disk too large for the 32-bit block layout");
            std::process::exit(1);
        }
        let boot_blocks = 512u32;
        let store_blocks = 1 + easy_svc::store::INDEX_BLOCKS as u32 + image_blocks as u32 + 64;
        let total_blocks = disk_blocks.max(1 + boot_blocks + store_blocks + 64);
        let layout = easy_svc::store::Layout::compute(total_blocks, boot_blocks, store_blocks)
            .expect("disk layout");
        let mut dev = FileDisk::create(dp, layout.total_blocks as usize * easy_svc::store::BLOCK)
            .unwrap_or_else(|e| { eprintln!("easy-manifests: create {}: {}", dp, e); std::process::exit(1); });
        layout.write(&mut dev);
        let cs = easy_svc::store::ContentStore::new(&layout);
        cs.format(&mut dev);
        // Store every ELF in the content-addressed region.
        for o in &owned {
            if o.image.is_empty() { continue; }
            if let Err(e) = cs.put(&mut dev, o.hash, &o.image) {
                eprintln!("easy-manifests: store put failed for {}: errno {}", String::from_utf8_lossy(&o.name), e);
                std::process::exit(1);
            }
        }
        // Store the rootfs blob by streaming from its file in block chunks.
        if let (Some((_, h, len)), Some(rp)) = (&rootfs_info, &rootfs_path) {
            use std::io::{Read, Seek, SeekFrom};
            let mut rf = std::fs::File::open(rp).unwrap_or_else(|e| { eprintln!("easy-manifests: rootfs open: {}", e); std::process::exit(1); });
            let mut cur_off: u64 = u64::MAX;
            let mut blk = [0u8; easy_svc::store::BLOCK];
            let res = cs.put_blocks(&mut dev, *h, *len, |off, out| {
                if off != cur_off {
                    if rf.seek(SeekFrom::Start(off)).is_err() { return false; }
                    cur_off = off;
                }
                blk = [0u8; easy_svc::store::BLOCK];
                let want = ((*len - off).min(easy_svc::store::BLOCK as u64)) as usize;
                if rf.read_exact(&mut blk[..want]).is_err() { return false; }
                cur_off += want as u64;
                *out = blk;
                true
            });
            if let Err(e) = res {
                eprintln!("easy-manifests: rootfs store put failed: errno {}", e);
                std::process::exit(1);
            }
        }
        let boot = easy_svc::store::Boot::new(&layout);
        if want_switch {
            let mut hdr = buf[..end].to_vec();
            easy_svc::manifest::set_boot_flags(&mut hdr, easy_svc::manifest::PFLAG_SWITCH);
            buf[..end].copy_from_slice(&hdr);
        }
        if !boot.stage(&mut dev, 1, cfg.generation, &buf[..end]) {
            eprintln!("easy-manifests: boot slot stage failed (manifest too large for a slot?)");
            std::process::exit(1);
        }
        if !boot.commit(&mut dev, cfg.generation, 1) {
            eprintln!("easy-manifests: boot current commit failed");
            std::process::exit(1);
        }
        if let Some(np) = &next_nickel {
            let ncfg: SystemCfg = match nickel_lang_core::deserialize::from_path(np) {
                Ok(c) => c,
                Err(e) => { eprintln!("easy-manifests: next nickel config error: {:?}", e); std::process::exit(1); }
            };
            let nbuf = build_generation(&ncfg, &owned);
            if !boot.stage(&mut dev, 0, ncfg.generation, &nbuf) {
                eprintln!("easy-manifests: next generation stage failed");
                std::process::exit(1);
            }
            eprintln!("easy-manifests: staged next generation {} in slot 0 ({} bytes)",
                ncfg.generation, nbuf.len());
        }
        eprintln!("easy-manifests: disk image {} ({} blocks, boot/store/data = {}/{}/{})",
            dp, layout.total_blocks, layout.boot_blocks, layout.store_blocks, layout.data_blocks);
    }
}

/// Block device backed by a file (sparse-capable; no whole-disk RAM copy).
struct FileDisk { f: std::fs::File }
impl FileDisk {
    fn create(path: &str, bytes: usize) -> std::io::Result<FileDisk> {
        let f = std::fs::OpenOptions::new().create(true).read(true).write(true).truncate(true).open(path)?;
        f.set_len(bytes as u64)?;
        Ok(FileDisk { f })
    }
}
impl easy_svc::store::BlockDev for FileDisk {
    fn blocks(&self) -> usize { (self.f.metadata().map(|m| m.len()).unwrap_or(0) / easy_svc::store::BLOCK as u64) as usize }
    fn read(&mut self, blk: usize, out: &mut [u8; easy_svc::store::BLOCK]) -> bool {
        use std::os::unix::fs::FileExt;
        self.f.read_exact_at(out, (blk * easy_svc::store::BLOCK) as u64).is_ok()
    }
    fn write(&mut self, blk: usize, data: &[u8; easy_svc::store::BLOCK]) -> bool {
        use std::os::unix::fs::FileExt;
        self.f.write_all_at(data, (blk * easy_svc::store::BLOCK) as u64).is_ok()
    }
}

fn build_generation(cfg: &SystemCfg, owned: &[OwnedSpec]) -> Vec<u8> {
    struct GenSpec {
        name: Vec<u8>, version: Vec<u8>, deps: Vec<u8>, argv: Vec<u8>, env: Vec<u8>,
        flags: u32, entry: u64, caps: Vec<u64>, provides: u32,
        sc_budget: u64, sc_period: u64, priority: u8, restart: u8,
        hash: u64, image: Vec<u8>,
    }
    let mut specs: Vec<GenSpec> = Vec::new();
    for ov in &cfg.services {
        if ov.enabled == Some(false) { continue; }
        let base = match owned.iter().find(|o| o.name == ov.name.as_bytes()) {
            Some(o) => o,
            None => continue,
        };
        let version = ov.version.clone().map(|v| v.into_bytes()).unwrap_or_else(|| base.version.clone());
        let deps = match &ov.deps {
            Some(d) => nul_join(&d.iter().map(|s| s.as_bytes().to_vec()).collect::<Vec<_>>()),
            None => base.deps.clone(),
        };
        let argv = match &ov.argv {
            Some(a) => nul_join(&a.iter().map(|s| s.as_bytes().to_vec()).collect::<Vec<_>>()),
            None => base.argv.clone(),
        };
        let env = match &ov.env {
            Some(e) => nul_join(&e.iter().map(|s| s.as_bytes().to_vec()).collect::<Vec<_>>()),
            None => base.env.clone(),
        };
        let (provides, caps) = match (ov.provides.as_deref(), ov.requires.as_deref()) {
            (Some(p), Some(r)) => {
                let mask = provides_mask_of(p);
                let words = match requires_words(r) { Ok(w) => w, Err(e) => { eprintln!("easy-manifests: next: {}: {}", ov.name, e); std::process::exit(1); } };
                (mask, words)
            }
            (Some(p), None) => (provides_mask_of(p), base.caps.clone()),
            (None, Some(r)) => (base.provides, match requires_words(r) { Ok(w) => w, Err(e) => { eprintln!("easy-manifests: next: {}: {}", ov.name, e); std::process::exit(1); } }),
            (None, None) => (base.provides, base.caps.clone()),
        };
        let flags = base.flags | flags_from(ov);
        let sc_budget = ov.sc_budget.unwrap_or(base.sc_budget);
        let sc_period = ov.sc_period.unwrap_or(base.sc_period);
        let priority = ov.priority.unwrap_or(base.priority);
        let restart = ov.restart.as_deref().map(restart_code).unwrap_or(base.restart);
        specs.push(GenSpec {
            name: base.name.clone(), version, deps, argv, env, flags,
            entry: base.entry, caps, provides, sc_budget, sc_period,
            priority, restart, hash: base.hash, image: base.image.clone(),
        });
    }
    let wire: Vec<easy_svc::manifest::ServiceSpec> = specs.iter().map(|g| easy_svc::manifest::ServiceSpec {
        name: &g.name, version: &g.version, deps: &g.deps, flags: g.flags, entry: g.entry,
        argv: &g.argv, env: &g.env, caps: &g.caps, provides: g.provides,
        sc_budget: g.sc_budget, sc_period: g.sc_period, priority: g.priority,
        restart: g.restart, image_hash: g.hash, image_len: g.image.len() as u64,
        rootfs_hash: 0, rootfs_len: 0,
    }).collect();
    let mut buf = vec![0u8; 4 << 20];
    let end = easy_svc::manifest::build_v3(&mut buf, &wire, cfg.generation).expect("next manifest build");
    buf.truncate(end);
    buf
}

/// In-memory block device over a byte slice (for `--disk` emission).
struct MemDisk<'a> { data: &'a mut [u8] }
impl<'a> easy_svc::store::BlockDev for MemDisk<'a> {
    fn blocks(&self) -> usize { self.data.len() / easy_svc::store::BLOCK }
    fn read(&mut self, blk: usize, out: &mut [u8; easy_svc::store::BLOCK]) -> bool {
        let o = blk * easy_svc::store::BLOCK;
        if o + easy_svc::store::BLOCK > self.data.len() { return false; }
        out.copy_from_slice(&self.data[o..o + easy_svc::store::BLOCK]);
        true
    }
    fn write(&mut self, blk: usize, data: &[u8; easy_svc::store::BLOCK]) -> bool {
        let o = blk * easy_svc::store::BLOCK;
        if o + easy_svc::store::BLOCK > self.data.len() { return false; }
        self.data[o..o + easy_svc::store::BLOCK].copy_from_slice(data);
        true
    }
}
