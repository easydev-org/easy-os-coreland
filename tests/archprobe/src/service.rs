use easy_svc::proto::IF_PLATFORM_IF;
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,
    CapDecl::Interface(IF_PLATFORM_IF),
    CapDecl::Untyped(20),
];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"archprobe", PROVIDES, REQUIRES);
easy_svc::embed_service!(SERVICE);
