// Declarative manifest for the issue #11 regression probe.
use easy_svc::proto::IF_NAME;
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[InterfaceDecl { kind: IF_NAME, name: b"bigpool" }];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,
    // issue #11: a declared 128 MiB pool untyped. Old arena_bits_for()
    // double-counted it (8 MiB base + 128 MiB > 128 MiB cap) and returned None
    // (spawn fail@0); declared untypeds are now carved from init's boot untyped.
    CapDecl::Untyped(27),
];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"bigpool", PROVIDES, REQUIRES);

easy_svc::embed_service!(SERVICE);
