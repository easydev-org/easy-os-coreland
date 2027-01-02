use easy_svc::proto::IF_DISPLAY;
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,
    CapDecl::Interface(IF_DISPLAY),
    CapDecl::Untyped(22),
];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"venusprobe", PROVIDES, REQUIRES);
easy_svc::embed_service!(SERVICE);
