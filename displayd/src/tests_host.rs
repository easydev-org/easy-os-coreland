//! Host unit tests for displayd's buffer/damage mechanism.
#![cfg(test)]

use super::*;
use core::prelude::v1::*;
use std::vec;
use std::vec::Vec;

fn disp() -> Display { Display::new(640, 480, 32) }

#[test]
fn geometry_stride_arena() {
    let d = disp();
    assert_eq!(d.stride(), 640 * 4);
    assert_eq!(d.buffer_bytes(), 640 * 4 * 480);
    assert_eq!(d.arena_bytes(), d.buffer_bytes() * MAX_BUFFERS as u32);
    assert_eq!(d.buffer_offset(0), Some(0));
    assert_eq!(d.buffer_offset(2), Some(2 * d.buffer_bytes()));
    assert_eq!(d.buffer_offset(3), None);
    assert_eq!(d.info_word(), 640 | (480 << 16) | (32 << 32));
}

#[test]
fn arena_frames_match_geometry() {
    // Default 64x48x32: 3 * 12288 = 36864 B -> one 2 MiB Frame.
    let d = Display::new(64, 48, 32);
    assert_eq!(d.arena_bytes(), 36864);
    assert_eq!(d.arena_frames(), 1);
    // 128x96x32: 3 * 49152 = 147456 B -> still one Frame.
    let d = Display::new(128, 96, 32);
    assert_eq!(d.arena_frames(), 1);
    // 1024x768x32: 3 * 3 MiB = 9 MiB -> ceil(9/2) = 5 x 2 MiB Frames.
    let d = Display::new(1024, 768, 32);
    assert_eq!(d.arena_bytes(), 9 * 1024 * 1024);
    assert_eq!(d.arena_frames(), 5);
    // Exactly 2 MiB fits in one Frame.
    let d = Display::new(512, 512, 32);
    assert_eq!(d.arena_bytes(), 3 * 1024 * 1024);
    assert_eq!(d.arena_frames(), 2);
    // 1920x1080x32: 3 * 8294400 = 24883200 B -> 12 Frames.
    let d = Display::new(1920, 1080, 32);
    assert_eq!(d.arena_frames(), 12);
}

#[test]
fn acquire_release_ownership() {
    let mut d = disp();
    let b0 = d.acquire_head(0, 7).unwrap();
    let b1 = d.acquire_head(0, 8).unwrap();
    let b2 = d.acquire_head(0, 9).unwrap();
    assert_eq!(d.acquire_head(0, 10).unwrap_err(), easy_svc::errno::ENOSPC);
    assert_eq!((b0, b1, b2), (0, 1, 2));
    // only the owner may release/present
    assert_eq!(d.release(b0, 99).unwrap_err(), easy_svc::errno::EACCES);
    assert_eq!(d.present(b0, 99).unwrap_err(), easy_svc::errno::EACCES);
    d.release(b1, 8).unwrap();
    let b1b = d.acquire_head(0, 42).unwrap();
    assert_eq!(b1b, 1);
    assert_eq!(d.release(5, 0).unwrap_err(), easy_svc::errno::EINVAL);
}

#[test]
fn present_and_flush_hook() {
    static mut COUNT: u32 = 0;
    fn hook() -> bool { unsafe { COUNT += 1; true } }
    let mut d = disp();
    d.flush_hook = Some(hook);
    let b = d.acquire_head(0, 1).unwrap();
    assert_eq!(d.present(b, 1).unwrap(), ());
    assert_eq!(d.presented_head(0), Some(b));
    assert_eq!(d.flush_count(), 1);
    assert_eq!(unsafe { COUNT }, 1);
    // presenting the same buffer again still flushes
    d.present(b, 1).unwrap();
    assert_eq!(d.flush_count(), 2);
    // presenting another buffer switches the presented one, releasing the old
    // presented buffer is allowed afterwards
    let b2 = d.acquire_head(0, 2).unwrap();
    d.present(b2, 2).unwrap();
    assert_eq!(d.presented_head(0), Some(b2));
    d.release(b, 1).unwrap();
    d.release(b2, 2).unwrap();
    assert_eq!(d.presented_head(0), None);
}

#[test]
fn damage_accumulates_clamps_and_drains() {
    let mut d = Display::new(100, 50, 32);
    let b = d.acquire_head(0, 1).unwrap();
    d.damage(b, 1, Rect { x: 10, y: 5, w: 20, h: 10 }).unwrap();
    // partial out of screen is clamped
    d.damage(b, 1, Rect { x: 90, y: 40, w: 50, h: 50 }).unwrap();
    // duplicate is coalesced
    d.damage(b, 1, Rect { x: 10, y: 5, w: 20, h: 10 }).unwrap();
    // fully out of screen is invalid
    assert_eq!(d.damage(b, 1, Rect { x: 100, y: 0, w: 1, h: 1 }).unwrap_err(), easy_svc::errno::EINVAL);
    assert_eq!(d.damage(b, 1, Rect { x: 0, y: 0, w: 0, h: 1 }).unwrap_err(), easy_svc::errno::EINVAL);
    let mut out = [0u8; 64];
    let n = d.take_damage(b, 1, &mut out).unwrap();
    assert_eq!(n, 2);
    let r0 = Rect {
        x: u16::from_le_bytes(out[0..2].try_into().unwrap()),
        y: u16::from_le_bytes(out[2..4].try_into().unwrap()),
        w: u16::from_le_bytes(out[4..6].try_into().unwrap()),
        h: u16::from_le_bytes(out[6..8].try_into().unwrap()),
    };
    let r1 = Rect {
        x: u16::from_le_bytes(out[8..10].try_into().unwrap()),
        y: u16::from_le_bytes(out[10..12].try_into().unwrap()),
        w: u16::from_le_bytes(out[12..14].try_into().unwrap()),
        h: u16::from_le_bytes(out[14..16].try_into().unwrap()),
    };
    assert_eq!(r0, Rect { x: 10, y: 5, w: 20, h: 10 });
    assert_eq!(r1, Rect { x: 90, y: 40, w: 10, h: 10 });
    // drained -> empty
    assert_eq!(d.take_damage(b, 1, &mut out).unwrap(), 0);
}

#[test]
fn damage_overflow_merges_to_bounding_box() {
    let mut d = Display::new(1000, 1000, 32);
    let b = d.acquire_head(0, 1).unwrap();
    for k in 0..MAX_DAMAGE {
        d.damage(b, 1, Rect { x: (k * 10) as u16, y: 0, w: 5, h: 5 }).unwrap();
    }
    // one more -> merged bounding rect covering x 0..5+... and new rect
    d.damage(b, 1, Rect { x: 500, y: 400, w: 20, h: 20 }).unwrap();
    let mut out = [0u8; 16];
    let n = d.take_damage(b, 1, &mut out).unwrap();
    assert_eq!(n, 1);
    let r = Rect {
        x: u16::from_le_bytes(out[0..2].try_into().unwrap()),
        y: u16::from_le_bytes(out[2..4].try_into().unwrap()),
        w: u16::from_le_bytes(out[4..6].try_into().unwrap()),
        h: u16::from_le_bytes(out[6..8].try_into().unwrap()),
    };
    assert_eq!(r, Rect { x: 0, y: 0, w: 520, h: 420 });
}

#[test]
fn frame_access_respects_buffer_owner() {
    // 1024x768x32 = 3 MiB buffers inside 2 MiB Frames: buffer 0 covers
    // frames 0..=1, buffer 1 covers frames 1..=2. A client may only fetch a
    // Frame that overlaps its own buffer or free buffers.
    let mut d = Display::new(1024, 768, 32);
    assert_eq!(d.buffer_bytes(), 3 << 20);
    let b0 = d.acquire_head(0, 10).unwrap();
    assert_eq!(b0, 0);
    assert!(d.frame_access(0, 10));
    assert!(d.frame_access(1, 10));
    // Frame 0 is inside buffer 0 (owned by 10): other clients denied.
    assert!(!d.frame_access(0, 20));
    // Frame 1 spans buffer 0 (owned by 10) and buffer 1 (free): 10 allowed,
    // 20 denied (it would map 10's pixels).
    assert!(!d.frame_access(1, 20));
    // Frames 3.. (buffers 1.. onwards) are free: anyone may fetch them.
    assert!(d.frame_access(3, 20));
    assert!(d.frame_access(4, 20));
    // Second client acquires buffer 1 (3 MiB at offset 3 MiB, frames 1..=3):
    // owner 10 may no longer fetch frame 1 (20's pixels), owner 20 may fetch
    // frames 1..3 (its own buffer) but not frame 0 (10's buffer).
    let b1 = d.acquire_head(0, 20).unwrap();
    assert_eq!(b1, 1);
    // Frame 1 overlaps both buffers (0 and 1) -> nobody gets it while both
    // are owned. Frame 2 is inside buffer 1 -> only owner 20. Frame 3 covers
    // free buffers -> anyone.
    assert!(!d.frame_access(1, 10)); // shared with 20's buffer
    assert!(!d.frame_access(1, 20)); // shared with 10's buffer
    assert!(d.frame_access(2, 20));  // frame 2 [4,6) MiB inside b1 [3,6)
    assert!(!d.frame_access(2, 10)); // frame 2 is 20's pixels
    assert!(d.frame_access(3, 20));  // free buffers
    assert!(!d.frame_access(0, 20)); // 10's pixels
    assert!(!d.frame_access(99, 20));
}

#[test]
fn dispatch_protocol() {
    let mut d = Display::new(64, 48, 32);
    assert_eq!(dispatch(&mut d, OP_INFO, 0, 0, 1, core::ptr::null_mut(), 0).unwrap(), 64 | (48 << 16) | (32 << 32));
    let id = dispatch(&mut d, OP_ACQUIRE_HEAD, 0, 0, 1, core::ptr::null_mut(), 0).unwrap();
    assert_eq!(id, 0);
    assert_eq!(dispatch(&mut d, OP_HEAD_COUNT, 0, 0, 1, core::ptr::null_mut(), 0).unwrap(), 1);
    assert_eq!(dispatch(&mut d, OP_STRIDE, 0, 0, 1, core::ptr::null_mut(), 0).unwrap(), 64 * 4);
    assert_eq!(dispatch(&mut d, OP_ARENA, 0, 0, 1, core::ptr::null_mut(), 0).unwrap(), 64 * 4 * 48 * MAX_BUFFERS as u64);
    assert_eq!(dispatch(&mut d, OP_FRAME_COUNT, 0, 0, 1, core::ptr::null_mut(), 0).unwrap(), 1);
    // present + presented on head 0
    dispatch(&mut d, OP_PRESENT_HEAD, 0, 0, 1, core::ptr::null_mut(), 0).unwrap();
    assert_eq!(dispatch(&mut d, OP_PRESENTED_HEAD, 0, 0, 1, core::ptr::null_mut(), 0).unwrap(), 0);
    // damage rect packed into word0 (x | y<<16 | w<<32 | h<<48)
    let w = 3u64 | (4u64 << 16) | (10u64 << 32) | (6u64 << 48);
    dispatch(&mut d, OP_DAMAGE_HEAD, 0, w, 1, core::ptr::null_mut(), 0).unwrap();
    let mut out = [0u8; 16];
    let n = dispatch(&mut d, OP_DAMAGE_TAKE_HEAD, 0, 0, 1, out.as_mut_ptr(), out.len()).unwrap();
    assert_eq!(n, 1);
    assert_eq!(u16::from_le_bytes(out[0..2].try_into().unwrap()), 3);
    // release then presented -> ENOENT
    dispatch(&mut d, OP_RELEASE_HEAD, 0, 0, 1, core::ptr::null_mut(), 0).unwrap();
    assert_eq!(dispatch(&mut d, OP_PRESENTED_HEAD, 0, 0, 1, core::ptr::null_mut(), 0).unwrap_err(), easy_svc::errno::ENOENT);
    // The old single-head op codes are gone (ENOSYS).
    for op in [2u32, 3, 4, 5, 6, 7] {
        assert_eq!(dispatch(&mut d, op, 0, 0, 1, core::ptr::null_mut(), 0).unwrap_err(), easy_svc::errno::ENOSYS);
    }
    assert_eq!(dispatch(&mut d, 999, 0, 0, 1, core::ptr::null_mut(), 0).unwrap_err(), easy_svc::errno::ENOSYS);

    #[test]
    fn multi_head_buffers_and_present() {
        let mut d = Display::with_heads(64, 48, 32, 2);
        assert_eq!(d.heads(), 2);
        assert_eq!(d.buffer_count(), 6);
        assert_eq!(d.arena_bytes(), d.buffer_bytes() * 6);
        assert_eq!(d.buffer_offset(5), Some(5 * d.buffer_bytes()));
        // each head has its own 3-buffer pool
        let a0 = d.acquire_head(0, 1).unwrap();
        let a1 = d.acquire_head(0, 2).unwrap();
        let a2 = d.acquire_head(0, 3).unwrap();
        assert_eq!((a0, a1, a2), (0, 1, 2));
        assert_eq!(d.acquire_head(0, 4).unwrap_err(), easy_svc::errno::ENOSPC);
        let b0 = d.acquire_head(1, 2).unwrap();
        assert_eq!(b0, 3);
        assert!(d.acquire_head(2, 1).is_err());
        // independent presented buffer per head
        d.present(a0, 1).unwrap();
        d.present(b0, 2).unwrap();
        assert_eq!(d.presented_head(0), Some(0));
        assert_eq!(d.presented_head(1), Some(3));
        assert_eq!(dispatch(&mut d, OP_HEAD_COUNT, 0, 0, 1, core::ptr::null_mut(), 0).unwrap(), 2);
        assert_eq!(dispatch(&mut d, OP_PRESENTED_HEAD, 0, 1, 1, core::ptr::null_mut(), 0).unwrap(), 3);
        // damage on head-1 buffer isolated from head-0 buffer
        d.damage(b0, 2, Rect { x: 0, y: 0, w: 2, h: 2 }).unwrap();
        let mut out = [0u8; 16];
        assert_eq!(d.take_damage(a0, 1, &mut out).unwrap(), 0);
        assert_eq!(d.take_damage(b0, 2, &mut out).unwrap(), 1);
    }
}
