use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[InterfaceDecl { kind: 24, name: b"vmmd" }];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,
    CapDecl::Untyped(22),
];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"vmmd", PROVIDES, REQUIRES);
easy_svc::embed_service!(SERVICE);
