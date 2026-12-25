// Declarative manifest for this server (see easy_svc::service).
use easy_svc::proto::{IF_FS_OPEN, IF_STORE};
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[InterfaceDecl { kind: IF_FS_OPEN, name: b"fs-image" }];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,
    CapDecl::Interface(IF_STORE), // disk rootfs read on demand from the store
    CapDecl::AllocFrame(21),      // legacy embedded image window (optional)
    // 4 x 2 MiB metadata cache arena frames (BlobFs entry/path/hash index).
    CapDecl::AllocFrame(21),
    CapDecl::AllocFrame(21),
    CapDecl::AllocFrame(21),
    CapDecl::AllocFrame(21),
];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"fs-image", PROVIDES, REQUIRES);

easy_svc::embed_service!(SERVICE);
