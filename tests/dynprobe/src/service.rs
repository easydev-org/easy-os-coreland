// Declarative manifest for the dynamic spawn / wait / kill probe (issue #10).
use easy_svc::proto::{IF_DISPLAY_MGR, IF_FS_OPEN, IF_INIT_CTL, IF_NAME, IF_NET_REQ, IF_PLATFORM_IF, IF_TIMER};
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,
    CapDecl::Interface(IF_INIT_CTL),
    CapDecl::Interface(IF_TIMER),
    CapDecl::Interface(IF_DISPLAY_MGR),
    CapDecl::Interface(IF_NAME),
    CapDecl::Untyped(22),
    CapDecl::Interface(IF_NET_REQ),
    CapDecl::Interface(IF_PLATFORM_IF),
    CapDecl::Interface(IF_FS_OPEN),
];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"dynprobe", PROVIDES, REQUIRES);
easy_svc::embed_service!(SERVICE);
