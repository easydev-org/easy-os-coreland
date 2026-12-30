//! virtio-snd — ring-3 audio playback server on virtio-core (`snd_dev`).
//! Device type 25.
//!
//! RPC:
//!   OP_COUNTS (0x90): -> jacks | streams<<8 | chmaps<<16 | controls<<24
//!   OP_PLAY   (0x91): arg = stream_id, word1 = len, cap0 = PCM data VA
//!   OP_START  (0x92): arg = stream_id, word1 = start (0/1)
//!   OP_RELEASE(0x93): arg = stream_id
//!   OP_SILENCE(0x94): arg = stream_id, word1 = frames

#![no_std]
#![no_main]
#![allow(unsafe_code)]

mod service;

use easyrt as e;
use easy_svc::{errno, session, Request, Server};

const OP_COUNTS: u32 = 0x90;
const OP_PLAY: u32 = 0x91;
const OP_START: u32 = 0x92;
const OP_RELEASE: u32 = 0x93;
const OP_SILENCE: u32 = 0x94;

struct SndSrv;

impl Server for SndSrv {
    fn handle(&mut self, req: Request) -> session::Action {
        let r: Result<u64, u32> = unsafe {
            match req.op {
                OP_COUNTS => {
                    let (mut j, mut s, mut c, mut ctl) = (0u32, 0u32, 0u32, 0u32);
                    let rc = virtio_core::snd_dev::virtio_snd_counts(&mut j, &mut s, &mut c, &mut ctl);
                    if rc < 0 { Err(errno::EIO) }
                    else { Ok((j as u64) | ((s as u64) << 8) | ((c as u64) << 16) | ((ctl as u64) << 24)) }
                }
                OP_PLAY => {
                    let len = req.word(1) as usize;
                    if len == 0 { Err(errno::EINVAL) }
                    else {
                        match easy_svc::ipc::with_recv_frame(&req, false, |va| virtio_core::snd_dev::virtio_snd_pcm_write(req.arg, va, len)) {
                            Some(rc) if rc >= 0 => Ok(rc as u64),
                            Some(_) => Err(errno::EIO),
                            None => Err(errno::EINVAL),
                        }
                    }
                }
                OP_START => {
                    let rc = virtio_core::snd_dev::virtio_snd_pcm_start(req.arg, req.word(1) as u8);
                    if rc >= 0 { Ok(rc as u64) } else { Err(errno::EIO) }
                }
                OP_RELEASE => {
                    let rc = virtio_core::snd_dev::virtio_snd_pcm_release(req.arg);
                    if rc >= 0 { Ok(rc as u64) } else { Err(errno::EIO) }
                }
                OP_SILENCE => {
                    let rc = virtio_core::snd_dev::virtio_snd_play_silence(req.arg, req.word(1) as u32);
                    if rc >= 0 { Ok(rc as u64) } else { Err(errno::EIO) }
                }
                _ => Err(errno::ENOSYS),
            }
        };
        session::Action::Reply(session::reply_result(r))
    }
}

fn main() -> ! {
    unsafe {
        let base = easy_virtio::init(25);
        if base == 0 {
            if let Some(bars) = easy_virtio::bars() {
                if virtio_core::snd_dev::virtio_snd_init_pci(easy_virtio::hal(), &bars) != 0 {
                    e::console_write(b"[virtio-snd] init failed (pci)\n"); e::exit(1);
                }
            } else {
                e::console_write(b"[virtio-snd] no mmio window\n"); e::exit(1);
            }
        } else if virtio_core::snd_dev::virtio_snd_init(easy_virtio::hal(), base as usize) != 0 {
            e::console_write(b"[virtio-snd] init failed\n"); e::exit(1);
        }
    }
    let (ep, rep) = match easy_virtio::server_caps() {
        Some(v) => v,
        None => { e::console_write(b"[virtio-snd] missing server caps\n"); e::exit(1); }
    };
    session::serve(ep, rep, SndSrv)
}

e::easy_entry!(main);

