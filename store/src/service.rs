// Declarative manifest for this server (see easy_svc::service).
use easy_svc::proto::IF_STORE;
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[InterfaceDecl { kind: IF_STORE, name: b"store" }];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,
    CapDecl::BootDisk(21), // 2 MiB block-device frame (boot/store/data regions)
];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"store", PROVIDES, REQUIRES);

easy_svc::embed_service!(SERVICE);
