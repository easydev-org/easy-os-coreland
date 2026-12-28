// Declarative manifest for the platform mechanism service.
use easy_svc::proto::{IF_PLATFORM_IF, IF_NAME};
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[
    InterfaceDecl { kind: IF_PLATFORM_IF, name: b"platform" },
];
pub const REQUIRES: &[CapDecl] = &[CapDecl::OwnEndpoint, CapDecl::OwnReply];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"platform", PROVIDES, REQUIRES);
easy_svc::embed_service!(SERVICE);
