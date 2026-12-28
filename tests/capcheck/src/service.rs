// Declarative manifest for the QEMU integration probe (see easy_svc::service).
use easy_svc::proto::{IF_DISPLAY_MGR, IF_FS_OPEN, IF_TIMER};
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[InterfaceDecl { kind: easy_svc::proto::IF_NAME, name: b"capcheck" }];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,
    CapDecl::Interface(IF_DISPLAY_MGR),
    CapDecl::Interface(IF_TIMER),
    // RAM untyped granted as startup cap slot 4: lets the service retype its
    // own objects (Frames, TCBs, VSpace roots, Reply objects, ...). 4 MiB so
    // it can still retype a 2 MiB large Frame for bulk FsSession reads after
    // the 4 KiB self-allocation test (issue #8).
    CapDecl::Untyped(22),
    // IF_FS_OPEN (fs-image): read the disk-backed rootfs blob via the store.
    CapDecl::Interface(IF_FS_OPEN),
];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"capcheck", PROVIDES, REQUIRES);

easy_svc::embed_service!(SERVICE);
