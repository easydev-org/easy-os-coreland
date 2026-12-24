// Declarative manifest for this server (see easy_svc::service).
use easy_svc::proto::IF_FS_OPEN;
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[InterfaceDecl { kind: IF_FS_OPEN, name: b"vfsd" }];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,
    CapDecl::Interface(IF_FS_OPEN), // lower fs request endpoint
    CapDecl::OwnReply,              // lower fs Reply object
    CapDecl::AllocFrame(12),        // 4 KiB shared session frame
    CapDecl::AllocFrame(21),        // 2 MiB overlay arena frame 0
    CapDecl::AllocFrame(21),        // 2 MiB overlay arena frame 1
    CapDecl::AllocFrame(12),        // 4 KiB path storage

];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"vfsd", PROVIDES, REQUIRES);

easy_svc::embed_service!(SERVICE);
