// Declarative manifest for this server (see easy_svc::service).
use easy_svc::proto::IF_NET_REQ;
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[InterfaceDecl { kind: IF_NET_REQ, name: b"virtio-net" }];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::DeviceUntyped(0),
    CapDecl::AllocFrame(21), // 2 MiB DMA arena
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,

];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"virtio-net", PROVIDES, REQUIRES);

easy_svc::embed_service!(SERVICE);
