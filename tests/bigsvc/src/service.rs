// Declarative manifest for the >2 MiB service-image regression probe.
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[];
pub const REQUIRES: &[CapDecl] = &[CapDecl::OwnEndpoint, CapDecl::OwnReply];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"bigsvc", PROVIDES, REQUIRES);

easy_svc::embed_service!(SERVICE);
