use easy_svc::proto::IF_PLATFORM_IF;
// Declarative manifest for this server (see easy_svc::service).
use easy_svc::proto::IF_AUDIO;
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[InterfaceDecl { kind: IF_AUDIO, name: b"virtio-snd" }];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::Interface(IF_PLATFORM_IF), // platform device inventory
    CapDecl::DmaUntyped(21),
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,
];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"virtio-snd", PROVIDES, REQUIRES);

easy_svc::embed_service!(SERVICE);
