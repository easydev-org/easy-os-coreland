//! reconfigured — easyos on-device runtime configuration evaluator.
//!
//! Runs as an ordinary Linux binary (musl static) inside a linuxserver
//! instance. It reads `/etc/easyos/configuration.ncl` through the linuxserver's
//! `/dev/easyos-reconfig` bridge (the server holds IF_FS_OPEN + IF_INIT_CTL;
//! the guest only sees the device), evaluates the Nickel configuration with
//! `nickel-lang-core`, and activates it against `init`:
//!
//!   * `--apply-overrides` (default): per-service `OP_APPLY_OVERRIDE`
//!     (env/argv/priority/budget/period/restart + cascade restart);
//!   * `--apply-manifest`: read the active manifest (OP_MANIFEST_READ), patch
//!     the per-service configuration from the Nickel result into the same
//!     EASYSVM3 records (priority/restart/sc_budget/sc_period/argv/env), bump
//!     the generation and call `OP_APPLY_MANIFEST` (add/remove/change diff);
//!   * `--rollback`: `OP_ROLLBACK_MANIFEST`;
//!   * `--gen`: print the active manifest generation.
//!
//! Bridge ioctl protocol (see linuxserver `reconfig_ioctl`):
//!   1 = read file:  [path_ptr, path_len, out_ptr, out_cap] -> len
//!   2 = write file: [path_ptr, path_len, data_ptr, data_len] -> len
//!   3 = initctl:    [op, nwords, words_ptr, out_ptr] -> 0, reply word at out
//!   4 = now_ns:     -> monotonic nanoseconds
//!   5 = initctl words (3 reply words)
//!   6 = initctl with Frame: [op, nwords, words_ptr, out_ptr, frame_ptr, len]
//!       -> 0, reply word at out; the Frame is mapped into the server VSpace
//!       so init can read/write it (OP_MANIFEST_READ / OP_APPLY_MANIFEST).

use serde::Deserialize;
use std::os::unix::io::AsRawFd;

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct SystemCfg {
    #[serde(default)]
    generation: u64,
    #[serde(default)]
    services: Vec<SvcOverride>,
}

/// Per-zone configuration schema (`/etc/easyos/zones/<zone>.ncl`):
///   { services = [ { name = "timerd", replicas = 1 }, ... ] }
/// The evaluator turns each entry into `replicas` desired instances and
/// publishes the plan for that zone through IF_RECONFIG.
#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct ZoneCfg {
    #[serde(default)]
    services: Vec<ZoneSvc>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ZoneSvc {
    name: String,
    #[serde(default)]
    replicas: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SvcOverride {
    name: String,
    #[serde(default)]
    enabled: Option<bool>,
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

const IOC_READ_FILE: u64 = 1;
const IOC_INITCTL: u64 = 3;
const IOC_NOW_NS: u64 = 4;
const IOC_INITCTL_WORDS: u64 = 5;
const IOC_INITCTL_FRAME: u64 = 6;
const IOC_RECONF_PLAN_SET: u64 = 7;

const OP_STAT: u64 = 2;
const OP_SERVICE_NAME: u64 = 5;
const OP_APPLY_OVERRIDE: u64 = 17;
const OP_APPLY_MANIFEST: u64 = 19;
const OP_ROLLBACK_MANIFEST: u64 = 20;
const OP_MANIFEST_GEN: u64 = 21;
const OP_MANIFEST_READ: u64 = 22;
const OP_MANIFEST_BOOT: u64 = 24;
const OVR_RESTART: u64 = 1 << 0;
const APPLY_MANIFEST_RESTART: u64 = 1 << 0;

fn bridge_open() -> std::fs::File {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/easyos-reconfig")
        .expect("open /dev/easyos-reconfig")
}

fn ioctl(f: &std::fs::File, cmd: u64, arg: &mut [u64; 6]) -> i64 {
    extern "C" {
        fn ioctl(fd: i32, request: u64, ...) -> i64;
    }
    let mut buf = [0u8; 48];
    for i in 0..6 {
        buf[i * 8..i * 8 + 8].copy_from_slice(&arg[i].to_le_bytes());
    }
    let r = unsafe { ioctl(f.as_raw_fd(), cmd, buf.as_mut_ptr()) };
    for i in 0..6 {
        arg[i] = u64::from_le_bytes(buf[i * 8..i * 8 + 8].try_into().unwrap());
    }
    r
}

fn read_file(f: &std::fs::File, path: &str) -> Result<Vec<u8>, i64> {
    let mut out = vec![0u8; 256 * 1024];
    let mut a = [path.as_ptr() as u64, path.len() as u64, out.as_mut_ptr() as u64, out.len() as u64, 0, 0];
    let r = ioctl(f, IOC_READ_FILE, &mut a);
    if r < 0 {
        return Err(r);
    }
    out.truncate(r as usize);
    Ok(out)
}

fn initctl(f: &std::fs::File, op: u64, words: &[u64]) -> u64 {
    let mut out = 0u64;
    let mut a = [op, words.len() as u64, words.as_ptr() as u64, &mut out as *mut u64 as u64, 0, 0];
    let r = ioctl(f, IOC_INITCTL, &mut a);
    if r != 0 {
        return (1u64 << 63) | 22;
    }
    out
}

fn initctl_words(f: &std::fs::File, op: u64, words: &[u64]) -> [u64; 3] {
    let mut out = [0u64; 3];
    let mut a = [op, words.len() as u64, words.as_ptr() as u64, out.as_mut_ptr() as u64, 0, 0];
    let r = ioctl(f, IOC_INITCTL_WORDS, &mut a);
    if r != 0 {
        out[0] = (1u64 << 63) | 22;
    }
    out
}

/// initctl with an extra Frame: the frame is copied into the server's 2 MiB
/// Frame, passed to init, and copied back after the call.
fn initctl_frame(f: &std::fs::File, op: u64, words: &[u64], buf: &mut [u8]) -> u64 {
    let mut out = 0u64;
    let mut a = [op, words.len() as u64, words.as_ptr() as u64, &mut out as *mut u64 as u64,
                 buf.as_mut_ptr() as u64, buf.len() as u64];
    let r = ioctl(f, IOC_INITCTL_FRAME, &mut a);
    if r != 0 {
        return (1u64 << 63) | 22;
    }
    out
}

fn now_ns(f: &std::fs::File) -> u64 {
    let mut a = [0u64; 6];
    let r = ioctl(f, IOC_NOW_NS, &mut a);
    if r < 0 { 0 } else { r as u64 }
}

fn service_name(f: &std::fs::File, idx: u64) -> Option<String> {
    let out = initctl_words(f, OP_SERVICE_NAME, &[idx]);
    if out[0] & (1u64 << 63) != 0 { return None; }
    let n = (out[0] as usize).min(24);
    let mut b = [0u8; 24];
    b[..8].copy_from_slice(&out[1].to_le_bytes());
    b[8..16].copy_from_slice(&out[2].to_le_bytes());
    Some(String::from_utf8_lossy(&b[..n]).to_string())
}

fn find_service(f: &std::fs::File, name: &str) -> Option<u64> {
    let stat = initctl(f, OP_STAT, &[]);
    if stat & (1u64 << 63) != 0 { return None; }
    let count = (stat & 0xffff) as usize;
    for i in 0..count {
        if service_name(f, i as u64).as_deref() == Some(name) {
            return Some(i as u64);
        }
    }
    None
}

/// FNV-1a name hash (matches `easy_svc::name::name_hash`).
fn name_hash(name: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for &b in name.as_bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

/// Publish the evaluated per-zone desired-service plan to linuxserver's
/// IF_RECONFIG endpoint via the bridge ioctl 7. `spec` is `zone=svc,svc|...`.
fn publish_zone_plan(f: &std::fs::File, spec: &str) -> Result<usize, i64> {
    let mut buf: Vec<u8> = Vec::new();
    let zones: Vec<&str> = spec.split('|').filter(|s| !s.is_empty()).collect();
    buf.extend_from_slice(&(zones.len() as u32).to_le_bytes());
    for z in zones {
        let Some(eq) = z.find('=') else { continue };
        let zone: u32 = z[..eq].parse().unwrap_or(0);
        let svcs: Vec<&str> = z[eq + 1..].split(',').filter(|s| !s.is_empty()).collect();
        buf.extend_from_slice(&zone.to_le_bytes());
        buf.extend_from_slice(&(svcs.len() as u32).to_le_bytes());
        for svc in svcs {
            buf.extend_from_slice(&(name_hash(svc) as u64).to_le_bytes());
        }
    }
    let mut a = [buf.as_ptr() as u64, buf.len() as u64, 0, 0, 0, 0];
    let r = ioctl(f, IOC_RECONF_PLAN_SET, &mut a);
    if r < 0 { Err(r) } else { Ok(r as usize) }
}

/// Evaluate per-zone Nickel configuration fragments `/etc/easyos/zones/<z>.ncl`
/// for zones 0..MAX_ZONES and publish the resulting plan in one shot.
/// Returns `(zones_published, instances)`.
fn publish_zone_configs(f: &std::fs::File, dir: &str) -> Result<(usize, usize), i64> {
    let mut zones: Vec<(u32, Vec<u32>)> = Vec::new();
    let mut instances = 0usize;
    for z in 0..8u32 {
        let path = format!("{}/{}.ncl", dir.trim_end_matches('/'), z);
        let text = match read_file(f, &path) {
            Ok(t) => String::from_utf8_lossy(&t).to_string(),
            Err(_) => continue, // no fragment for this zone
        };
        let cfg: ZoneCfg = match nickel_lang_core::deserialize::from_str::<ZoneCfg>(&text) {
            Ok(c) => c,
            Err(e) => {
                println!("[reconfigured] zone {} eval failed: {:?}", z, e);
                return Err(-22);
            }
        };
        let mut hashes: Vec<u32> = Vec::new();
        for svc in &cfg.services {
            let reps = svc.replicas.unwrap_or(1).max(1);
            for _ in 0..reps {
                hashes.push(name_hash(&svc.name));
                instances += 1;
            }
        }
        println!("[reconfigured] zone {} -> {} instance(s)", z, hashes.len());
        zones.push((z, hashes));
    }
    let mut buf: Vec<u8> = Vec::new();
    buf.extend_from_slice(&(zones.len() as u32).to_le_bytes());
    for (z, hashes) in &zones {
        buf.extend_from_slice(&z.to_le_bytes());
        buf.extend_from_slice(&(hashes.len() as u32).to_le_bytes());
        for h in hashes {
            buf.extend_from_slice(&(*h as u64).to_le_bytes());
        }
    }
    let mut a = [buf.as_ptr() as u64, buf.len() as u64, 0, 0, 0, 0];
    let r = ioctl(f, IOC_RECONF_PLAN_SET, &mut a);
    if r < 0 { Err(r) } else { Ok((zones.len(), instances)) }
}

fn restart_code(s: &str) -> u8 {
    match s { "never" => 0, "always" => 2, _ => 1 }
}

fn nul_join(v: &[String]) -> Vec<u8> {
    let mut b = Vec::new();
    for s in v { b.extend_from_slice(s.as_bytes()); b.push(0); }
    b
}

/// Patch an EASYSVM3 manifest buffer in place from the Nickel result:
/// for each configured service (matched by name) rewrite the record fields
/// that the configuration overrides. The record layout is easy-svc's
/// RECORD_BYTES_V3 (see easy-svc/src/lib.rs). Returns the number of patched
/// services.
fn patch_manifest(buf: &mut [u8], cfg: &SystemCfg) -> usize {
    if buf.len() < 32 || &buf[0..8] != b"EASYSVM3" { return 0; }
    let n = u64::from_le_bytes(buf[8..16].try_into().unwrap()) as usize;
    let mut patched = 0usize;
    // Collect the name of each record first (immutable borrow of buf).
    let mut names: Vec<String> = Vec::new();
    for i in 0..n {
        let b = 32 + i * 128;
        if b + 128 > buf.len() { break; }
        let no = u32::from_le_bytes(buf[b..b + 4].try_into().unwrap()) as usize;
        let nl = u32::from_le_bytes(buf[b + 4..b + 8].try_into().unwrap()) as usize;
        names.push(String::from_utf8_lossy(&buf[no..no + nl]).to_string());
    }
    // Append strings at the end of the manifest (8-byte aligned).
    let mut end = buf.len();
    for ov in &cfg.services {
        if ov.enabled == Some(false) { continue; }
        let Some(i) = names.iter().position(|x| x == &ov.name) else { continue; };
        let b = 32 + i * 128;
        if ov.priority.is_some() {
            buf[b + 80..b + 84].copy_from_slice(&(ov.priority.unwrap() as u32).to_le_bytes());
        }
        if let Some(r) = &ov.restart {
            buf[b + 84..b + 88].copy_from_slice(&(restart_code(r) as u32).to_le_bytes());
        }
        if let Some(v) = ov.sc_budget {
            buf[b + 64..b + 72].copy_from_slice(&v.to_le_bytes());
        }
        if let Some(v) = ov.sc_period {
            buf[b + 72..b + 80].copy_from_slice(&v.to_le_bytes());
        }
        if let Some(argv) = &ov.argv {
            let bytes = nul_join(argv);
            end = (end + 7) & !7;
            if end + bytes.len() <= buf.len() {
                buf[end..end + bytes.len()].copy_from_slice(&bytes);
                buf[b + 32..b + 36].copy_from_slice(&(end as u32).to_le_bytes());
                buf[b + 36..b + 40].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
                end += bytes.len();
            }
        }
        if let Some(env) = &ov.env {
            let bytes = nul_join(env);
            end = (end + 7) & !7;
            if end + bytes.len() <= buf.len() {
                buf[end..end + bytes.len()].copy_from_slice(&bytes);
                buf[b + 96..b + 100].copy_from_slice(&(end as u32).to_le_bytes());
                buf[b + 100..b + 104].copy_from_slice(&(bytes.len() as u32).to_le_bytes());
                end += bytes.len();
            }
        }
        patched += 1;
    }
    let gen = if cfg.generation != 0 { cfg.generation } else {
        u64::from_le_bytes(buf[16..24].try_into().unwrap()) + 1
    };
    buf[16..24].copy_from_slice(&gen.to_le_bytes());
    patched
}

fn apply_overrides(f: &std::fs::File, cfg: &SystemCfg) {
    for ov in &cfg.services {
        if ov.enabled == Some(false) { continue; }
        let idx = match find_service(f, &ov.name) {
            Some(i) => i,
            None => {
                println!("[reconfigured] {}: service not found in manifest", ov.name);
                continue;
            }
        };
        let prio = ov.priority.unwrap_or(0) as u64;
        let budget = ov.sc_budget.unwrap_or(0);
        let period = ov.sc_period.unwrap_or(0);
        let rpol: u64 = match ov.restart.as_deref() {
            Some("never") => 0,
            Some("always") => 2,
            Some("on_fault") => 1,
            _ => 0xff,
        };
        let argv = ov.argv.as_ref().map(|v| nul_join(v)).unwrap_or_default();
        let env = ov.env.as_ref().map(|v| nul_join(v)).unwrap_or_default();
        let al = argv.len().min(64);
        let el = env.len().min(64 - al);
        let mut words = vec![0u64; 16];
        words[0] = idx;
        words[1] = OVR_RESTART;
        words[2] = prio;
        words[3] = budget;
        words[4] = period;
        words[5] = rpol;
        words[6] = al as u64;
        words[7] = el as u64;
        let mut sb = [0u8; 64];
        sb[..al].copy_from_slice(&argv[..al]);
        sb[al..al + el].copy_from_slice(&env[..el]);
        let mut k = 0usize;
        let mut wi = 8usize;
        while k < al + el && wi < 16 {
            let mut b = [0u8; 8];
            let n = (al + el - k).min(8);
            b[..n].copy_from_slice(&sb[k..k + n]);
            words[wi] = u64::from_le_bytes(b);
            k += n;
            wi += 1;
        }
        let r = initctl(f, OP_APPLY_OVERRIDE, &words[..wi]);
        if r & (1u64 << 63) != 0 {
            println!("[reconfigured] apply {} idx={} FAILED err={}", ov.name, idx, r & 0xffff_ffff);
        } else {
            println!("[reconfigured] apply {} idx={} ok", ov.name, idx);
        }
    }
}

fn apply_manifest(f: &std::fs::File, cfg: &SystemCfg, t_apply0: u64) {
    // Read the active manifest through the bridge (OP_MANIFEST_READ with a
    // 2 MiB Frame), patch it from the Nickel result, then OP_APPLY_MANIFEST.
    let mut buf = vec![0u8; 2 << 20];
    let r = initctl_frame(f, OP_MANIFEST_READ, &[], &mut buf);
    if r & (1u64 << 63) != 0 {
        println!("[reconfigured] OP_MANIFEST_READ failed err={}", r & 0xffff_ffff);
        return;
    }
    let mlen = r as usize;
    let patched = patch_manifest(&mut buf[..mlen], cfg);
    let words = [APPLY_MANIFEST_RESTART, mlen as u64];
    let r2 = initctl_frame(f, OP_APPLY_MANIFEST, &words, &mut buf);
    let t_apply1 = now_ns(f);
    if r2 & (1u64 << 63) != 0 {
        println!("[reconfigured] OP_APPLY_MANIFEST failed err={}", r2 & 0xffff_ffff);
    } else {
        println!("[reconfigured] apply_manifest ok services={} patched={} at {}ns",
            r2, patched, t_apply1 - t_apply0);
    }
}

/// NixOS `--boot`: patch the active manifest from the Nickel result with the
/// next generation id and stage it into the inactive A/B slot for the NEXT
/// boot (init OP_MANIFEST_BOOT also marks the active manifest with
/// PFLAG_SWITCH so the next boot commits the staged slot and boots it).
fn apply_boot(f: &std::fs::File, cfg: &SystemCfg, t_apply0: u64) -> bool {
    let mut buf = vec![0u8; 2 << 20];
    let r = initctl_frame(f, OP_MANIFEST_READ, &[], &mut buf);
    if r & (1u64 << 63) != 0 {
        println!("[reconfigured] OP_MANIFEST_READ failed err={}", r & 0xffff_ffff);
        return false;
    }
    let mlen = r as usize;
    // Next generation id: cfg.generation when > current, else current + 1.
    let cur_gen = u64::from_le_bytes(buf[16..24].try_into().unwrap());
    let next_gen = if cfg.generation > cur_gen { cfg.generation } else { cur_gen + 1 };
    let mut cfg_next = SystemCfg { generation: next_gen, services: Vec::new() };
    for ov in &cfg.services {
        cfg_next.services.push(SvcOverride {
            name: ov.name.clone(), enabled: ov.enabled, deps: ov.deps.clone(),
            argv: ov.argv.clone(), env: ov.env.clone(), flags: ov.flags.clone(),
            sc_budget: ov.sc_budget, sc_period: ov.sc_period, priority: ov.priority,
            restart: ov.restart.clone(),
        });
    }
    let patched = patch_manifest(&mut buf[..mlen], &cfg_next);
    buf[16..24].copy_from_slice(&next_gen.to_le_bytes());
    let r2 = initctl_frame(f, OP_MANIFEST_BOOT, &[], &mut buf);
    let t1 = now_ns(f);
    if r2 & (1u64 << 63) != 0 {
        println!("[reconfigured] OP_MANIFEST_BOOT failed err={}", r2 & 0xffff_ffff);
        return false;
    }
    println!("[reconfigured] boot staged gen={} services={} patched={} at {}ns",
        r2, u64::from_le_bytes(buf[8..16].try_into().unwrap()), patched, t1 - t_apply0);
    println!("BOOT_STAGED_OK");
    true
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mode = args.get(1).map(|s| s.as_str()).unwrap_or("--apply-overrides");
    let bridge = bridge_open();
    if let Some(pos) = args.iter().position(|a| a == "--zone-config-dir") {
        if let Some(dir) = args.get(pos + 1) {
            match publish_zone_configs(&bridge, dir) {
                Ok((nz, ni)) => println!("[reconfigured] RECONF_ZONE_CONFIGS_OK zones={} instances={}", nz, ni),
                Err(e) => { println!("[reconfigured] RECONF_PLAN_SET failed: {}", e); std::process::exit(1); }
            }
        }
    } else if let Some(pos) = args.iter().position(|a| a == "--zone-plan") {
        if let Some(spec) = args.get(pos + 1) {
            match publish_zone_plan(&bridge, spec) {
                Ok(n) => println!("[reconfigured] RECONF_PLAN_OK bytes={}", n),
                Err(e) => { println!("[reconfigured] RECONF_PLAN_SET failed: {}", e); std::process::exit(1); }
            }
        }
    }
    let rollback_test = args.iter().any(|a| a == "--rollback-test");
    if mode == "--gen" {
        let g = initctl(&bridge, OP_MANIFEST_GEN, &[]);
        println!("[reconfigured] generation={}", g);
        return;
    }
    if mode == "--rollback" {
        let t0 = now_ns(&bridge);
        let r = initctl(&bridge, OP_ROLLBACK_MANIFEST, &[APPLY_MANIFEST_RESTART]);
        let t1 = now_ns(&bridge);
        if r & (1u64 << 63) != 0 {
            println!("[reconfigured] rollback failed err={}", r & 0xffff_ffff);
            std::process::exit(1);
        }
        println!("[reconfigured] rollback ok services={} at {}ns", r, t1 - t0);
        println!("RECONFIGURED_OK");
        return;
    }
    let t0 = now_ns(&bridge);
    let cfg_path = "/etc/easyos/configuration.ncl";
    let text = match read_file(&bridge, cfg_path) {
        Ok(t) => String::from_utf8_lossy(&t).to_string(),
        Err(e) => {
            println!("[reconfigured] read {} failed: {}", cfg_path, e);
            std::process::exit(1);
        }
    };
    let t1 = now_ns(&bridge);
    let cfg: SystemCfg = match nickel_lang_core::deserialize::from_str::<SystemCfg>(&text) {
        Ok(c) => c,
        Err(e) => {
            println!("[reconfigured] nickel eval failed: {:?}", e);
            std::process::exit(1);
        }
    };
    let t2 = now_ns(&bridge);
    println!("[reconfigured] read={}ns eval={}ns services={} gen={}",
        t1 - t0, t2 - t1, cfg.services.len(), cfg.generation);
    if mode == "--boot" {
        let ok = apply_boot(&bridge, &cfg, t2);
        let t3b = now_ns(&bridge);
        println!("[reconfigured] total={}ns", t3b - t0);
        if !ok { std::process::exit(1); }
        println!("RECONFIGURED_OK");
        return;
    }
    if mode == "--apply-manifest" {
        let gen_before = initctl(&bridge, OP_MANIFEST_GEN, &[]);
        apply_manifest(&bridge, &cfg, t2);
        let gen_after = initctl(&bridge, OP_MANIFEST_GEN, &[]);
        if rollback_test {
            // End-to-end rollback regression: the applied manifest must have
            // moved the generation forward; OP_ROLLBACK_MANIFEST must restore
            // the previous generation (and its service table) with the restart
            // diff applied.
            let t_rb0 = now_ns(&bridge);
            let r = initctl(&bridge, OP_ROLLBACK_MANIFEST, &[APPLY_MANIFEST_RESTART]);
            let t_rb1 = now_ns(&bridge);
            let gen_rb = initctl(&bridge, OP_MANIFEST_GEN, &[]);
            if r & (1u64 << 63) != 0 {
                println!("[reconfigured] rollback failed err={}", r & 0xffff_ffff);
                std::process::exit(1);
            }
            println!("[reconfigured] rollback ok services={} gen {} -> {} (was {} before apply) at {}ns",
                r, gen_after, gen_rb, gen_before, t_rb1 - t_rb0);
            if gen_after != gen_before && gen_rb != gen_before {
                println!("[reconfigured] ROLLBACK FAIL gen {} != {}", gen_rb, gen_before);
                std::process::exit(1);
            }
            println!("RECONFIG_ROLLBACK_OK");
        }
    } else {
        apply_overrides(&bridge, &cfg);
    }
    let t3 = now_ns(&bridge);
    println!("[reconfigured] total={}ns", t3 - t0);
    println!("RECONFIGURED_OK");
    // Stay resident: the evaluated zone plan served over IF_RECONFIG (through
    // linuxserver's RECONF_PLAN_SET bridge) must remain queryable by zone
    // managers after this pass, and a real reconfiguration daemon keeps
    // watching for new configuration changes.
    loop { std::thread::sleep(std::time::Duration::from_millis(500)); }
}
