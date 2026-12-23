// Declarative manifest for this server (see easy_svc::service).
use easy_svc::proto::IF_FS_OPEN;
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[InterfaceDecl { kind: IF_FS_OPEN, name: b"fs-image" }];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,
    CapDecl::AllocFrame(21), // 2 MiB image window

];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"fs-image", PROVIDES, REQUIRES);

easy_svc::embed_service!(SERVICE);
