// Declarative manifest for this server (see easy_svc::service).
use easy_svc::proto::IF_VSOCK;
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[InterfaceDecl { kind: IF_VSOCK, name: b"virtio-vsock" }];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::VirtioDevice { device_id: 19, base: 0xfeb0_0000 },
    CapDecl::AllocFrame(21),
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,
];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"virtio-vsock", PROVIDES, REQUIRES);

easy_svc::embed_service!(SERVICE);
