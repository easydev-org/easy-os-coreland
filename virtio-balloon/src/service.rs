// Declarative manifest for this server (see easy_svc::service).
use easy_svc::proto::IF_BALLOON;
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[InterfaceDecl { kind: IF_BALLOON, name: b"virtio-balloon" }];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::VirtioDevice { device_id: 5, base: 0xfeb0_0000 },
    CapDecl::AllocFrame(21),
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,
];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"virtio-balloon", PROVIDES, REQUIRES);

easy_svc::embed_service!(SERVICE);
