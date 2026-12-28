// Declarative manifest for the issue-#4 memory-manager probe.
use easy_svc::proto::{IF_MEMMGR, IF_TIMER};
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,
    CapDecl::Interface(IF_MEMMGR),
    CapDecl::Interface(IF_TIMER),
    CapDecl::Untyped(14),
    CapDecl::Untyped(14),
    CapDecl::Untyped(14),
    CapDecl::Untyped(14),
    CapDecl::Untyped(14),
    CapDecl::Untyped(14),
];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"memcheck", PROVIDES, REQUIRES);

easy_svc::embed_service!(SERVICE);
