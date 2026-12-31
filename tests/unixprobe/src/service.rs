use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
use easy_svc::unixsock::IF_AF_UNIX;
pub const PROVIDES: &[InterfaceDecl] = &[];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,
    CapDecl::Interface(IF_AF_UNIX),
];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"unixprobe", PROVIDES, REQUIRES);
easy_svc::embed_service!(SERVICE);
