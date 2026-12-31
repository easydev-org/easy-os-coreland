// Declarative manifest for this server (see easy_svc::service).
use easy_svc::proto::IF_CONSOLE;
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[InterfaceDecl { kind: IF_CONSOLE, name: b"consoled" }];
pub const REQUIRES: &[CapDecl] = &[CapDecl::OwnEndpoint, CapDecl::OwnReply];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"consoled", PROVIDES, REQUIRES);

easy_svc::embed_service!(SERVICE);
