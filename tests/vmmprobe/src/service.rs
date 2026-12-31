use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,
    CapDecl::Interface(24),
];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"vmmprobe", PROVIDES, REQUIRES);
easy_svc::embed_service!(SERVICE);
