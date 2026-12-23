// Declarative manifest for this server (see easy_svc::service).
use easy_svc::proto::{IF_DISPLAY_MGR, IF_DISPLAY};
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};
pub const PROVIDES: &[InterfaceDecl] = &[
    InterfaceDecl { kind: IF_DISPLAY_MGR, name: b"displayd" },
    InterfaceDecl { kind: IF_DISPLAY, name: b"fb" },
];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,
    CapDecl::AllocFrame(22),        // 4 MiB framebuffer arena
    CapDecl::Interface(IF_DISPLAY), // virtio-gpu flush endpoint (optional at runtime)

];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"displayd", PROVIDES, REQUIRES);

easy_svc::embed_service!(SERVICE);
