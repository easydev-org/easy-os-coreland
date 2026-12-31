use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
use easy_svc::unixsock::IF_AF_UNIX;
use easy_svc::zone::IF_ZONE_CTL;
pub const PROVIDES: &[InterfaceDecl] = &[InterfaceDecl { kind: IF_AF_UNIX, name: b"af_unix" }];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,
    CapDecl::Interface(IF_ZONE_CTL),
];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"unixd", PROVIDES, REQUIRES);
easy_svc::embed_service!(SERVICE);
