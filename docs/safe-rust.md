# Safe Rust service layer (stage 1)

Coreland services can now be written in safe Rust (`#![deny(unsafe_code)]`):
the `unsafe` surface is confined to the foundational crates
(`easyrt`, `easy-alloc`, `easy-svc`, drivers).

## Layers

| crate | role |
|---|---|
| `easyrt::safe` | typed capability + RAII facade over the raw seL4 ABI: `Untyped` (retype frames/child untypeds/endpoint/notification/reply/TCB/VSpace), `Frame`/`MappedFrame` (Page_Map with explicit PageTable creation, Page_Unmap on `Drop`, safe byte slices), `VSpace`, `Endpoint` (call/send/recv), `Reply` (reply, reply_with_untyped/frame), `Notification`, `Tcb`, `Message` (label/words/badge + adopted capability delivered into `RECV_SLOT`). Every owned cap deletes its slot on `Drop`. |
| `easy-alloc` | `alloc` support (`Vec`, `Box`, `BTreeMap`): a first-fit free-list over a 64 KiB static heap that grows on demand by asking `memmgr` for a power-of-two child untyped, retyping 4 KiB Frames and mapping them into a reserved VA window (`0x6000_0000_0000`). Installs `#[global_allocator]`. |
| `easy-svc` | startup page (`startup::cap_slot`), session protocol, `memmgr::MemClient`, FS/net/store wire protocols. |

## Service template

```rust
#![no_std]
#![no_main]
#![deny(unsafe_code)]
extern crate alloc;

use easyrt::safe::{Endpoint, Untyped};
use alloc::vec::Vec;

fn main() -> ! {
    easy_alloc::init_memmgr(mm_ep_slot, pt_untyped_slot);
    let timer = Endpoint::from_slot(timer_slot).expect("timer");
    let _ = timer.call(1, &[]);            // OP_NOW_NS
    let mut v: Vec<u64> = Vec::new();
    v.push(1);
    loop { easyrt::safe::yield_now(); }
}
easyrt::easy_entry!(main);
```

`easy_entry!` expands with `#[allow(unsafe_code)]` on the entry shim so
`#![deny(unsafe_code)]` works for the whole service binary.

## Verification

`tests/safecheck` is a `#![deny(unsafe_code)]` QEMU probe. It asserts:

* `Endpoint::from_slot` + `Endpoint::call` to the timer service;
* `Untyped::retype_frame` -> `Frame::map_self` -> `MappedFrame::bytes_mut`
  read/write -> `Drop` unmaps;
* `Vec`/`BTreeMap` growing through `memmgr` past the static heap
  (`easy_alloc::grow_chunks() > 0`), contents preserved.

`tests/run_qemu.sh` requires `SAFECHECK_OK` alongside `CAPCHECK_OK`,
`BIGSVC_OK` and `MEMCHECK_OK`.

## Kernel alignment required by the layer

Bringing up the allocator exposed structural deviations from seL4 in the
kernel (fixed in easy-os-kernel `7a860c62` + `31f8cf1c` + `0edb9173`):

* global MDB list across CNodes/tasks (`slot_token` encodes CNode object id +
  slot index; `cteInsert` on IPC cap transfer links the receiver's copy to the
  sender's cap; `revoke_mdb_subtree` resolves children across tasks);
* `setUntypedCapAsFull` when a child untyped covers the parent region;
* `isCapRevocable` per seL4 (untyped, re-badged ep/ntfn, IRQ handler, I/O port);
* `sameRegionAs(untyped, cap)` and `decodeUntypedInvocation` use the cap's own
  pointer + blockSize, never the base-keyed untyped table;
* a retype that cannot create even one object returns `NotEnoughMemory`
  instead of a silent empty success.
