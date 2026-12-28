use easy_svc::proto::IF_PLATFORM_IF;
// Declarative manifest for this server (see easy_svc::service).
use easy_svc::proto::IF_DISPLAY;
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[InterfaceDecl { kind: IF_DISPLAY, name: b"virtio-gpu" }];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::Interface(IF_PLATFORM_IF), // platform device inventory
    CapDecl::AllocFrame(21), // 2 MiB DMA arena (frame 0)
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,
    CapDecl::AllocFrame(21), // second 2 MiB DMA frame: 1024x768x32 scanout is 3 MiB

];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"virtio-gpu", PROVIDES, REQUIRES);

easy_svc::embed_service!(SERVICE);
