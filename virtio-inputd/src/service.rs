use easy_svc::proto::IF_PLATFORM_IF;
// Declarative manifest for this server (see easy_svc::service).
use easy_svc::proto::IF_INPUT;
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[InterfaceDecl { kind: IF_INPUT, name: b"virtio-inputd" }];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::Interface(IF_PLATFORM_IF), // platform device inventory
    CapDecl::DmaUntyped(21), // 2 MiB DMA arena
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,

];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"virtio-inputd", PROVIDES, REQUIRES);

easy_svc::embed_service!(SERVICE);
