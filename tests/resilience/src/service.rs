// Declarative manifest for the fault-supervision / IF_INIT_CTL probe.
use easy_svc::proto::{IF_INIT_CTL, IF_NAME};
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[InterfaceDecl { kind: IF_NAME, name: b"resilience" }];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,
    CapDecl::Interface(IF_INIT_CTL),
    CapDecl::Untyped(20),
];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"resilience", PROVIDES, REQUIRES).with_restart(easy_svc::service::RESTART_ALWAYS);

easy_svc::embed_service!(SERVICE);
