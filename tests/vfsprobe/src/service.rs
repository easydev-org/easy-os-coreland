// Declarative manifest for the chained interface resolution probe (issue #12).
use easy_svc::proto::{IF_FS_OPEN};
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,
    CapDecl::Interface(IF_FS_OPEN),
];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"vfsprobe", PROVIDES, REQUIRES);
easy_svc::embed_service!(SERVICE);
