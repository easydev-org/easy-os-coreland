//! reconfigured — easyos on-device runtime configuration evaluator.
//!
//! Runs as an ordinary Linux binary (musl static) inside a linuxserver
//! instance. It reads `/etc/easyos/configuration.ncl` through the linuxserver's
//! `/dev/easyos-reconfig` bridge (the server holds IF_FS_OPEN + IF_INIT_CTL;
//! the guest only sees the device), evaluates the Nickel configuration with
//! `nickel-lang-core`, and applies the resulting per-service overrides to
//! `init` via `OP_APPLY_OVERRIDE` (env/argv/priority/budget/period/restart,
//! optional restart with dependency cascade).
//!
//! Bridge ioctl protocol (see linuxserver `reconfig_ioctl`):
//!   1 = read file:  [path_ptr, path_len, out_ptr, out_cap] -> len
//!   2 = write file: [path_ptr, path_len, data_ptr, data_len] -> len
//!   3 = initctl:    [op, nwords, words_ptr, out_ptr] -> 0, reply word at out
//!   4 = now_ns:     -> monotonic nanoseconds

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

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SvcOverride {
    name: String,
    #[serde(default)]
    enabled: Option<bool>,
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
}

const IOC_READ_FILE: u64 = 1;
const IOC_WRITE_FILE: u64 = 2;
const IOC_INITCTL: u64 = 3;
const IOC_NOW_NS: u64 = 4;
const IOC_INITCTL_WORDS: u64 = 5;

const OP_STAT: u64 = 2;
const OP_SERVICE_NAME: u64 = 5;
const OP_APPLY_OVERRIDE: u64 = 17;
const OVR_RESTART: u64 = 1 << 0;

fn bridge_open() -> std::fs::File {
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/easyos-reconfig")
        .expect("open /dev/easyos-reconfig")
}

fn ioctl(f: &std::fs::File, cmd: u64, arg: &mut [u64; 4]) -> i64 {
    // libc::ioctl(fd, request, arg) on x86_64 Linux: request is c_ulong.
    extern "C" {
        fn ioctl(fd: i32, request: u64, ...) -> i64;
    }
    let mut buf = [0u8; 32];
    for i in 0..4 {
        buf[i * 8..i * 8 + 8].copy_from_slice(&arg[i].to_le_bytes());
    }
    let r = unsafe { ioctl(f.as_raw_fd(), cmd, buf.as_mut_ptr()) };
    for i in 0..4 {
        arg[i] = u64::from_le_bytes(buf[i * 8..i * 8 + 8].try_into().unwrap());
    }
    r
}

fn read_file(f: &std::fs::File, path: &str) -> Result<Vec<u8>, i64> {
    let mut out = vec![0u8; 256 * 1024];
    let mut a = [path.as_ptr() as u64, path.len() as u64, out.as_mut_ptr() as u64, out.len() as u64];
    let r = ioctl(f, IOC_READ_FILE, &mut a);
    if r < 0 {
        return Err(r);
    }
    out.truncate(r as usize);
    Ok(out)
}

fn initctl(f: &std::fs::File, op: u64, words: &[u64]) -> u64 {
    let mut out = 0u64;
    let mut a = [op, words.len() as u64, words.as_ptr() as u64, &mut out as *mut u64 as u64];
    let r = ioctl(f, IOC_INITCTL, &mut a);
    if r != 0 {
        return (1u64 << 63) | 22;
    }
    out
}

fn now_ns(f: &std::fs::File) -> u64 {
    let mut a = [0u64; 4];
    let r = ioctl(f, IOC_NOW_NS, &mut a);
    if r < 0 { 0 } else { r as u64 }
}

/// Multi-word initctl call through the bridge (3 reply words).
fn initctl_words(f: &std::fs::File, op: u64, words: &[u64]) -> [u64; 3] {
    let mut out = [0u64; 3];
    let mut a = [op, words.len() as u64, words.as_ptr() as u64, out.as_mut_ptr() as u64];
    let r = ioctl(f, IOC_INITCTL_WORDS, &mut a);
    if r != 0 { out[0] = (1u64 << 63) | 22; }
    out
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
    let mut names = Vec::new();
    for i in 0..count {
        let n = service_name(f, i as u64);
        if let Some(ref s) = n { names.push(format!("{}:{}", i, s)); }
        if n.as_deref() == Some(name) {
            return Some(i as u64);
        }
    }
    let _ = names;
    None
}

fn main() {
    let bridge = bridge_open();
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
    for ov in &cfg.services {
        if ov.enabled == Some(false) { continue; }
        // Resolve the service index by its manifest name (OP_STAT count +
        // OP_SERVICE_NAME per index, multi-word reply through the bridge).
        let idx = match ov.options.as_ref().and_then(|m| m.get("index")).and_then(|v| v.as_u64()) {
            Some(i) => i,
            None => match find_service(&bridge, &ov.name) {
                Some(i) => i,
                None => {
                    println!("[reconfigured] {}: service not found in manifest", ov.name);
                    continue;
                }
            },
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
        let argv = ov.argv.as_ref().map(|v| {
            let mut b = Vec::new();
            for s in v { b.extend_from_slice(s.as_bytes()); b.push(0); }
            b
        }).unwrap_or_default();
        let env = ov.env.as_ref().map(|v| {
            let mut b = Vec::new();
            for s in v { b.extend_from_slice(s.as_bytes()); b.push(0); }
            b
        }).unwrap_or_default();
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
        let r = initctl(&bridge, OP_APPLY_OVERRIDE, &words[..wi]);
        let t3 = now_ns(&bridge);
        if r & (1u64 << 63) != 0 {
            println!("[reconfigured] apply {} idx={} FAILED err={}", ov.name, idx, r & 0xffff_ffff);
        } else {
            println!("[reconfigured] apply {} idx={} ok at {}ns", ov.name, idx, t3 - t2);
        }
    }
    let t4 = now_ns(&bridge);
    println!("[reconfigured] total={}ns", t4 - t0);
    println!("RECONFIGURED_OK");
}
