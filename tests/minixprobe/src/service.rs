// Declarative manifest for the fs-minix persistence probe (P3.11).
use easy_svc::proto::IF_FS_OPEN;
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,
    CapDecl::AllocFrame(21),
    CapDecl::Interface(IF_FS_OPEN),
];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"minixprobe", PROVIDES, REQUIRES);
easy_svc::embed_service!(SERVICE);
