// Declarative manifest for this server (see easy_svc::service).
use easy_svc::proto::IF_NET_REQ;
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[InterfaceDecl { kind: IF_NET_REQ, name: b"virtio-vsock" }];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::DeviceUntyped(0),
    CapDecl::AllocFrame(21),
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,
];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"virtio-vsock", PROVIDES, REQUIRES);

easy_svc::embed_service!(SERVICE);
