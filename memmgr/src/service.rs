// Declarative manifest for this server (see easy_svc::service).
use easy_svc::proto::IF_MEMMGR;
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[InterfaceDecl { kind: IF_MEMMGR, name: b"memmgr" }];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,
    // Pool untyped: the large RAM untyped the manager splits into child
    // untypeds handed to clients. Manifest: `{ kind = "untyped", bits = 24 }`.
    CapDecl::Untyped(24),
];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"memmgr", PROVIDES, REQUIRES);

easy_svc::embed_service!(SERVICE);
