// Declarative manifest for the safe-Rust QEMU probe.
use easy_svc::proto::{IF_MEMMGR, IF_NAME, IF_TIMER};
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[InterfaceDecl { kind: IF_NAME, name: b"safecheck" }];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,
    CapDecl::Interface(IF_MEMMGR),
    CapDecl::Interface(IF_TIMER),
    CapDecl::Untyped(20),
    CapDecl::Untyped(20),
];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"safecheck", PROVIDES, REQUIRES);

easy_svc::embed_service!(SERVICE);
