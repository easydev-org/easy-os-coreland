use easy_svc::proto::IF_PLATFORM_IF;
// Declarative manifest for this server (see easy_svc::service).
use easy_svc::proto::IF_DISPLAY;
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[InterfaceDecl { kind: IF_DISPLAY, name: b"virtio-gpud" }];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::Interface(IF_PLATFORM_IF), // platform device inventory
    CapDecl::DmaUntyped(22), // 4 MiB DMA arena (contiguous: 3 MiB scanout)
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,

];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"virtio-gpud", PROVIDES, REQUIRES);

easy_svc::embed_service!(SERVICE);
