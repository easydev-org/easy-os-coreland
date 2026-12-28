// Declarative manifest for the platform mechanism service.
use easy_svc::proto::{IF_INIT_CTL, IF_PLATFORM_IF};
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[
    InterfaceDecl { kind: IF_PLATFORM_IF, name: b"platform" },
];
pub const REQUIRES: &[CapDecl] = &[CapDecl::OwnEndpoint, CapDecl::OwnReply, CapDecl::Interface(IF_INIT_CTL)];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"platform", PROVIDES, REQUIRES);
easy_svc::embed_service!(SERVICE);
