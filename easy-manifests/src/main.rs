//! easy-manifests — host tool that builds a boot manifest (`EASYSVM1`) from
//! the per-server `SERVICE` declarations in each crate.
//!
//! Usage: `easy-manifests OUT.bin [ELF_DIR]`
//! Each workspace server's `SERVICE` (single source of truth) gives name,
//! flags, default argv/env, provided interfaces (bitmask) and capability
//! requirements (encoded cap words). When `ELF_DIR` is given, ELF images named
//! after the server crates are embedded and their entry points recorded.

#![allow(dead_code)]
mod console_decl { include!("../../console/src/service.rs"); }
mod timer_decl { include!("../../timer/src/service.rs"); }
mod nameserver_decl { include!("../../nameserver/src/service.rs"); }
mod displayd_decl { include!("../../displayd/src/service.rs"); }
mod fs_image_decl { include!("../../fs-image/src/service.rs"); }
mod fs_minix_decl { include!("../../fs-minix/src/service.rs"); }
mod fs_sqfs_decl { include!("../../fs-sqfs/src/service.rs"); }
mod vfsd_decl { include!("../../vfsd/src/service.rs"); }
mod virtio_blk_decl { include!("../../virtio-blk/src/service.rs"); }
mod virtio_net_decl { include!("../../virtio-net/src/service.rs"); }
mod virtio_gpu_decl { include!("../../virtio-gpu/src/service.rs"); }
mod virtio_input_decl { include!("../../virtio-input/src/service.rs"); }
mod virtio_rng_decl { include!("../../virtio-rng/src/service.rs"); }
mod virtio_serial_decl { include!("../../virtio-serial/src/service.rs"); }
mod virtio_scsi_decl { include!("../../virtio-scsi/src/service.rs"); }
mod virtio_p9_decl { include!("../../virtio-p9/src/service.rs"); }
mod virtio_vsock_decl { include!("../../virtio-vsock/src/service.rs"); }
mod virtio_balloon_decl { include!("../../virtio-balloon/src/service.rs"); }
mod virtio_snd_decl { include!("../../virtio-snd/src/service.rs"); }
mod netstack_decl { include!("../../netstack/src/service.rs"); }

use easy_svc::service::ServiceDecl;

fn provides_mask(d: &ServiceDecl) -> u32 {
    let mut m = 0u32;
    for i in d.provides { if i.kind < 32 { m |= 1 << i.kind; } }
    m
}

fn split_nul(s: &[u8], sep: u8) -> Vec<u8> {
    let mut out = Vec::new();
    for tok in s.split(|&c| c == sep) {
        if !tok.is_empty() { out.extend_from_slice(tok); out.push(0); }
    }
    out
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let out_path = args.get(1).cloned().unwrap_or_else(|| "manifest.bin".into());
    let elf_dir = args.get(2).cloned();
    let decls: &[&ServiceDecl] = &[
        &console_decl::SERVICE, &timer_decl::SERVICE, &nameserver_decl::SERVICE,
        &displayd_decl::SERVICE, &virtio_gpu_decl::SERVICE, &virtio_input_decl::SERVICE,
        &virtio_blk_decl::SERVICE, &virtio_net_decl::SERVICE, &virtio_rng_decl::SERVICE,
        &virtio_serial_decl::SERVICE, &virtio_scsi_decl::SERVICE, &virtio_p9_decl::SERVICE,
        &virtio_vsock_decl::SERVICE, &virtio_balloon_decl::SERVICE, &virtio_snd_decl::SERVICE,
        &fs_image_decl::SERVICE, &fs_minix_decl::SERVICE, &fs_sqfs_decl::SERVICE,
        &vfsd_decl::SERVICE, &netstack_decl::SERVICE,
    ];
    // Prepare per-service records + images (read before borrowing the buffer).
    let mut names: Vec<Vec<u8>> = Vec::new();
    let mut images: Vec<Vec<u8>> = Vec::new();
    let mut metas: Vec<(u32, u64, Vec<u8>, Vec<u64>, u32)> = Vec::new();
    for d in decls {
        let name = d.name.to_vec();
        let image = match &elf_dir {
            Some(dir) => match std::fs::read(format!("{}/{}", dir, String::from_utf8_lossy(d.name))) {
                Ok(v) => v,
                Err(_) => continue,
            },
            None => Vec::new(),
        };
        let entry = if image.len() >= 32 { u64::from_le_bytes(image[24..32].try_into().unwrap()) } else { 0 };
        let mut caps = vec![0u64; 16];
        let n = d.cap_words(&mut caps);
        caps.truncate(n);
        let mut argv = split_nul(d.argv, b' ');
        let env = split_nul(d.env, b'\n');
        argv.extend_from_slice(&env);
        names.push(name);
        images.push(image);
        metas.push((d.flags, entry, argv, caps, provides_mask(d)));
    }
    let n = metas.len();
    let mut buf = vec![0u8; 16 << 20];
    {
        let mut tmp: Vec<(&[u8], u32, u64, &[u8], &[u64], u32)> = Vec::new();
        for i in 0..n {
            let (flags, entry, argv, caps, pm) = &metas[i];
            tmp.push((&names[i], *flags, *entry, argv, caps, *pm));
        }
        easy_svc::manifest::build_full(&mut buf, &tmp).expect("manifest build");
    }
    // Metadata end: records are followed by names/argv/caps appended in order;
    // the highest name/argv/cap end is the end of metadata.
    let mut end = 16 + n * easy_svc::manifest::RECORD_BYTES;
    for i in 0..n {
        let b = 16 + i * easy_svc::manifest::RECORD_BYTES;
        let g = |o: usize| u32::from_le_bytes([buf[o], buf[o + 1], buf[o + 2], buf[o + 3]]) as usize;
        end = end.max(g(b) + g(b + 4)); // name
        end = end.max(g(b + 32) + metas[i].2.len()); // argv+env
        end = end.max(g(b + 36) + g(b + 40) * 8); // caps
    }
    end = (end + 7) & !7;
    for i in 0..n {
        if images[i].is_empty() { continue; }
        end = easy_svc::manifest::place_image(&mut buf, end, i, &images[i]).unwrap();
    }
    std::fs::write(&out_path, &buf[..end]).unwrap();
    eprintln!("easy-manifests: {} services -> {} ({} bytes)", n, out_path, end);
}
