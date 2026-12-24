// Declarative manifest for this server (see easy_svc::service).
use easy_svc::proto::{IF_NET_REQ, IF_NET_DEV};
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[InterfaceDecl { kind: IF_NET_REQ, name: b"netstack" }];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,
    CapDecl::Interface(IF_NET_DEV), // virtio-net
];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"netstack", PROVIDES, REQUIRES);

easy_svc::embed_service!(SERVICE);
