// Declarative manifest for the zone manager (see easy_svc::service).
use easy_svc::proto::IF_INIT_CTL;
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
use easy_svc::zone::{IF_ZONE_ADMIN_CTL, IF_ZONE_CTL};
pub const PROVIDES: &[InterfaceDecl] = &[
    InterfaceDecl { kind: IF_ZONE_CTL, name: b"zone-ctl" },
    InterfaceDecl { kind: IF_ZONE_ADMIN_CTL, name: b"zone-admin-ctl" },
];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,
    CapDecl::Interface(IF_INIT_CTL),
    CapDecl::OptionalInterface(27),
];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"zoned", PROVIDES, REQUIRES);
easy_svc::embed_service!(SERVICE);
