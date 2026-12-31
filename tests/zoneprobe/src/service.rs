use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
use easy_svc::zone::{IF_ZONE_ADMIN_CTL, IF_ZONE_CTL};
pub const PROVIDES: &[InterfaceDecl] = &[];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,
    CapDecl::Interface(IF_ZONE_CTL),
    CapDecl::Interface(IF_ZONE_ADMIN_CTL),
];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"zoneprobe", PROVIDES, REQUIRES);
easy_svc::embed_service!(SERVICE);
