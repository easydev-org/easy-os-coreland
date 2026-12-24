// Declarative manifest for this server (see easy_svc::service).
use easy_svc::proto::IF_AUDIO;
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[InterfaceDecl { kind: IF_AUDIO, name: b"virtio-snd" }];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::VirtioDevice { device_id: 25, base: 0xfeb0_0000 },
    CapDecl::AllocFrame(21),
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,
];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"virtio-snd", PROVIDES, REQUIRES);

easy_svc::embed_service!(SERVICE);
