// Declarative manifest for this server (see easy_svc::service).
use easy_svc::proto::IF_BLK_REQ;
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[InterfaceDecl { kind: IF_BLK_REQ, name: b"virtio-scsi" }];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::VirtioDevice { device_id: 8, base: 0xfeb0_0000 },
    CapDecl::AllocFrame(21),
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,
];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"virtio-scsi", PROVIDES, REQUIRES);

easy_svc::embed_service!(SERVICE);
