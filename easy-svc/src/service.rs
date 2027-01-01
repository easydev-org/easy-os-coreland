//! Declarative service description.
//!
//! Every server crate carries a `SERVICE: ServiceDecl` describing what it is,
//! which interfaces it **provides** and which capabilities it **requires**
//! (device untyped, DMA/framebuffer arena frame, another server's interface,
//! its own request endpoint / Reply object). This is the single source of
//! truth for building the boot manifest (`easy-manifests`) and for init to
//! wire capabilities — servers never ask for raw slot numbers.
//!
//! Runtime encoding in the manifest cap word (`u64`):
//!   * `CAP_OWN_EP`             — init creates the service's request endpoint
//!                                and installs it at this startup slot.
//!   * `CAP_OWN_REPLY`          — init creates a Reply object for the server.
//!   * `CAP_IF_KIND | kind`     — init installs the endpoint of the server that
//!                                *provides* interface `kind` (IF_* constant).
//!   * `CAP_DEV_BASE | paddr`   — the seL4 device untyped whose physical range
//!                                covers `paddr` (selected by BootInfo
//!                                `{paddr, sizeBits, isDevice}`).
//!   * `CAP_ALLOC_FRAME | bits` — init allocates a Frame of 2^bits from RAM.
//!   * otherwise                — a raw slot in init's CNode (tests).

pub const CAP_OWN_EP: u64 = 1 << 60;
pub const CAP_OWN_REPLY: u64 = 1 << 59;
pub const CAP_IF_KIND: u64 = 1 << 61;
/// Marks an interface requirement as optional: when no service provides the
/// interface, init still installs the startup slot (with the null cap 0) so
/// the following declared slots keep their indices. Used e.g. by `zoned`'s
/// optional IF_VMM backend (issue #27).
pub const CAP_IF_OPTIONAL: u64 = 1 << 51;
/// Mask of the interface kind payload in an interface cap word.
pub const CAP_IF_KIND_MASK: u64 = 0xffff;
pub const CAP_ALLOC_FRAME: u64 = 1 << 62;
/// A RAM untyped capability (`Untyped_Retype` source) carved from init's boot
/// untyped by init and installed in the child's CNode; the child's BootInfo
/// `untyped` range points at this slot so `easy_svc::caps` can create objects
/// (Frames, TCBs, VSpaces, Reply objects, Endpoints, SchedContexts, ...).
/// Low byte = size bits.
pub const CAP_UNTYPED: u64 = 1 << 55;
/// The seL4 iRqControl capability (slot 4 of the root task), granted to a
/// platform mechanism service so IRQ/MSI routing is invoked outside init.
pub const CAP_IRQ_CONTROL: u64 = 1 << 54;
/// The root task's seL4 master IOSpace capability (slot 8; only present when a
/// DMAR IOMMU exists), granted to the DMA-domain broker so it can mint
/// per-device IOSpace capabilities (`seL4_X86_IOSpace_CapData`).
pub const CAP_IO_SPACE: u64 = 1 << 53;
/// A RAM untyped of 1 << bits bytes for a DMA arena built from 4 KiB Frames
/// (issue #18: the driver retypes 4 KiB Frames lazily/up front so each frame
/// can be handed to the platform DMA-domain broker as a Frame capability).
/// Encoded exactly like `CAP_UNTYPED` so init's child-BootInfo range logic
/// (`child_ut_slot`/`child_ut_bits`) still points at a usable untyped.
pub const CAP_DMA_UNTYPED: u64 = 1 << 52;
/// A device untyped selected by physical address: payload = base address
/// (low 52 bits). Matches the BootInfo device untyped whose range covers it.
pub const CAP_DEV_BASE: u64 = 1 << 57;
/// Mask for the physical base address payload of `CAP_DEV_BASE`.
pub const CAP_DEV_BASE_MASK: u64 = (1u64 << 52) - 1;
/// A virtio-mmio device selected by its virtio `DeviceID`: payload =
/// (device_id << 48) | base (low 48 bits). init scans the platform's
/// virtio-mmio device untypeds, maps each window temporarily and reads the
/// virtio DeviceID register (offset 0x008), then grants the matching one.
pub const CAP_DEV_VIRTIO: u64 = 1 << 56;
/// Mask for the virtio device id payload of `CAP_DEV_VIRTIO`.
pub const CAP_DEV_VIRTIO_ID_MASK: u64 = 0xff;
/// Mask for the physical base payload of `CAP_DEV_VIRTIO`.
pub const CAP_DEV_VIRTIO_BASE_MASK: u64 = (1u64 << 48) - 1;

/// A capability requirement declared by a server.
#[derive(Clone, Copy)]
pub enum CapDecl {
    /// The service's own request endpoint (created by init).
    OwnEndpoint,
    /// The service's own Reply object (created by init).
    OwnReply,
    /// Endpoint of the server providing this interface kind (`IF_*`).
    Interface(u16),
    /// Optional interface: the provider may be absent; init installs cap 0
    /// in the startup slot (issue #27).
    OptionalInterface(u16),
    /// The platform device untyped covering this physical address (MMIO base),
    /// selected by init from BootInfo's `{paddr, sizeBits, isDevice}` list.
    DeviceUntypedAt(u64),
    /// A virtio-mmio device selected by virtio DeviceID (plus MMIO base start
    /// to scan from, e.g. `0xfeb00000` on the x86 microvm).
    VirtioDevice { device_id: u8, base: u64 },
    /// A Frame of `1 << size_bits` bytes allocated by init (2 MiB DMA arena,
    /// framebuffer arena, ...).
    AllocFrame(u8),
    /// A RAM untyped region of `1 << size_bits` bytes carved by init from its
    /// boot untyped; lets the service retype its own objects.
    Untyped(u8),
    /// A RAM untyped region of `1 << size_bits` bytes used as a DMA arena of
    /// 4 KiB Frames (issue #18: each Frame cap can be mapped by the platform
    /// DMA-domain broker). Same object as `Untyped`; distinct declaration so
    /// the manifest is self-documenting.
    DmaUntyped(u8),
    /// The root task's seL4 `IRQControl` capability (IRQ/MSI routing).
    IrqControl,
    /// The root task's seL4 master `IOSpace` capability (x86 VT-d master cap,
    /// present only when an IOMMU is described by ACPI DMAR).
    IoSpace,
}

impl CapDecl {
    pub const fn encode(self) -> u64 {
        match self {
            CapDecl::OwnEndpoint => CAP_OWN_EP,
            CapDecl::OwnReply => CAP_OWN_REPLY,
            CapDecl::Interface(k) => CAP_IF_KIND | k as u64,
            CapDecl::OptionalInterface(k) => CAP_IF_KIND | CAP_IF_OPTIONAL | k as u64,
            CapDecl::DeviceUntypedAt(base) => CAP_DEV_BASE | (base & CAP_DEV_BASE_MASK),
            CapDecl::VirtioDevice { device_id, base } =>
                CAP_DEV_VIRTIO | (((device_id as u64) & CAP_DEV_VIRTIO_ID_MASK) << 48)
                    | (base & CAP_DEV_VIRTIO_BASE_MASK),
            CapDecl::AllocFrame(bits) => CAP_ALLOC_FRAME | bits as u64,
            CapDecl::Untyped(bits) => CAP_UNTYPED | bits as u64,
            CapDecl::DmaUntyped(bits) => CAP_DMA_UNTYPED | bits as u64,
            CapDecl::IrqControl => CAP_IRQ_CONTROL,
            CapDecl::IoSpace => CAP_IO_SPACE,
        }
    }
    pub const fn decode(w: u64) -> CapDecl {
        if w & CAP_OWN_EP != 0 { CapDecl::OwnEndpoint }
        else if w & CAP_OWN_REPLY != 0 { CapDecl::OwnReply }
        else if w & CAP_IF_KIND != 0 {
            let k = (w & 0xffff) as u16;
            if w & CAP_IF_OPTIONAL != 0 { CapDecl::OptionalInterface(k) } else { CapDecl::Interface(k) }
        }
        else if w & CAP_DEV_BASE != 0 { CapDecl::DeviceUntypedAt(w & CAP_DEV_BASE_MASK) }
        else if w & CAP_DEV_VIRTIO != 0 {
            CapDecl::VirtioDevice {
                device_id: ((w >> 48) & CAP_DEV_VIRTIO_ID_MASK) as u8,
                base: w & CAP_DEV_VIRTIO_BASE_MASK,
            }
        }
        else if w & CAP_ALLOC_FRAME != 0 { CapDecl::AllocFrame((w & 0xff) as u8) }
        else if w & CAP_DMA_UNTYPED != 0 { CapDecl::DmaUntyped((w & 0xff) as u8) }
        else if w & CAP_UNTYPED != 0 { CapDecl::Untyped((w & 0xff) as u8) }
        else if w == CAP_IRQ_CONTROL { CapDecl::IrqControl }
        else if w == CAP_IO_SPACE { CapDecl::IoSpace }
        else { CapDecl::Interface((w & 0xffff) as u16) }
    }
}

/// An interface implemented by a server.
#[derive(Clone, Copy)]
pub struct InterfaceDecl {
    pub kind: u16,
    pub name: &'static [u8],
}

/// Restart policy for a service (init supervision).
pub const RESTART_NEVER: u8 = 0;
pub const RESTART_ON_FAULT: u8 = 1;
pub const RESTART_ALWAYS: u8 = 2;

/// The declarative manifest of one server.
#[derive(Clone, Copy)]
pub struct ServiceDecl {
    pub name: &'static [u8],
    pub flags: u32,
    /// Default argv (space-separated); manifest env as `K=V` lines.
    pub argv: &'static [u8],
    pub env: &'static [u8],
    /// Declared version string (free-form, e.g. "0.1.0").
    pub version: &'static [u8],
    /// Service names this service depends on (space-separated); init starts
    /// dependencies first and waits for them to signal ready.
    pub deps: &'static [u8],
    /// Scheduler resources: (budget, period) in ticks (0 = init default) and
    /// priority (0 = init default).
    pub sc_budget: u64,
    pub sc_period: u64,
    pub priority: u8,
    /// Restart policy (`RESTART_*`).
    pub restart: u8,
    pub provides: &'static [InterfaceDecl],
    pub requires: &'static [CapDecl],
}

impl ServiceDecl {
    pub const fn new(name: &'static [u8], provides: &'static [InterfaceDecl],
                     requires: &'static [CapDecl]) -> ServiceDecl {
        ServiceDecl { name, flags: 0, argv: b"", env: b"", version: b"0.1.0", deps: b"",
            sc_budget: 0, sc_period: 0, priority: 0, restart: RESTART_ON_FAULT,
            provides, requires }
    }
    pub const fn with_argv(mut self, argv: &'static [u8]) -> Self { self.argv = argv; self }
    pub const fn with_env(mut self, env: &'static [u8]) -> Self { self.env = env; self }
    pub const fn with_flags(mut self, flags: u32) -> Self { self.flags = flags; self }
    pub const fn with_version(mut self, v: &'static [u8]) -> Self { self.version = v; self }
    pub const fn with_deps(mut self, deps: &'static [u8]) -> Self { self.deps = deps; self }
    pub const fn with_resources(mut self, budget: u64, period: u64, prio: u8) -> Self {
        self.sc_budget = budget; self.sc_period = period; self.priority = prio; self
    }
    pub const fn with_restart(mut self, policy: u8) -> Self { self.restart = policy; self }
    pub const fn provides_interface(&self, kind: u16) -> bool {
        let mut i = 0;
        while i < self.provides.len() {
            if self.provides[i].kind == kind { return true; }
            i += 1;
        }
        false
    }
    /// Encode required caps into manifest cap words (startup slot order: the
    /// i-th requirement is installed at startup cap slot i -> CNode slot 16+i).
    pub fn cap_words(&self, out: &mut [u64]) -> usize {
        let n = self.requires.len().min(out.len());
        for i in 0..n { out[i] = self.requires[i].encode(); }
        n
    }
    /// Const-compatible version for the compile-time embedded meta blob.
    pub const fn cap_words_const(&self, out: &mut [u64]) -> usize {
        let n = if self.requires.len() < out.len() { self.requires.len() } else { out.len() };
        let mut i = 0;
        while i < n {
            out[i] = self.requires[i].encode();
            i += 1;
        }
        n
    }
}

/// A manifest entry built from a `ServiceDecl`: the encoded cap words are
/// produced by `cap_words`, and `entry` is the ELF entry point (filled by the
/// manifest builder from the image's ELF header).
#[derive(Clone, Copy)]
pub struct ServiceEntry {
    pub decl: &'static ServiceDecl,
    pub entry: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROV: &[InterfaceDecl] = &[InterfaceDecl { kind: 5, name: b"x" }];
    const REQS: &[CapDecl] = &[
        CapDecl::OwnEndpoint,
        CapDecl::OwnReply,
        CapDecl::Interface(5),
        CapDecl::DeviceUntypedAt(0xfeb0_1000),
        CapDecl::AllocFrame(21),
    ];
    #[test]
    fn cap_decl_roundtrip() {
        let d = ServiceDecl::new(b"svc", PROV, REQS);
        assert_eq!(d.name, b"svc");
        assert!(d.provides_interface(5));
        assert!(!d.provides_interface(6));
        let mut words = [0u64; 8];
        let n = d.cap_words(&mut words);
        assert_eq!(n, 5);
        assert!(matches!(CapDecl::decode(words[0]), CapDecl::OwnEndpoint));
        assert!(matches!(CapDecl::decode(words[1]), CapDecl::OwnReply));
        // discriminated checks for the payload variants
        assert!(matches!(CapDecl::decode(words[2]), CapDecl::Interface(5)));
        assert!(matches!(CapDecl::decode(words[3]), CapDecl::DeviceUntypedAt(0xfeb0_1000)));
        assert!(matches!(CapDecl::decode(words[4]), CapDecl::AllocFrame(21)));
        let vd = CapDecl::VirtioDevice { device_id: 16, base: 0xfeb0_0000 }.encode();
        assert!(matches!(CapDecl::decode(vd), CapDecl::VirtioDevice { device_id: 16, base: 0xfeb0_0000 }));
        let ut = CapDecl::Untyped(23).encode();
        assert!(matches!(CapDecl::decode(ut), CapDecl::Untyped(23)));
        assert_eq!(words[0], CAP_OWN_EP);
        assert_eq!(words[1], CAP_OWN_REPLY);
        assert_eq!(words[2], CAP_IF_KIND | 5);
        // Optional interface: encoded with CAP_IF_OPTIONAL and decodes back.
        let opt = CapDecl::OptionalInterface(24).encode();
        assert_eq!(opt, CAP_IF_KIND | CAP_IF_OPTIONAL | 24);
        assert!(matches!(CapDecl::decode(opt), CapDecl::OptionalInterface(24)));
        assert_eq!(words[3], CAP_DEV_BASE | 0xfeb0_1000);
        assert_eq!(words[4], CAP_ALLOC_FRAME | 21);
        // helper constructor
        let d2 = d.with_flags(1).with_argv(b"a b").with_env(b"K=V");
        assert_eq!(d2.flags, 1);
        assert_eq!(d2.argv, b"a b");
        assert_eq!(d2.env, b"K=V");
    }
}

/// Emit the server's declarative manifest record into the ELF `.easy_svc_meta`
/// section (compile-time constant; discovered automatically by the manifest
/// tool). Usage in `service.rs`: `easy_svc::embed_service!(SERVICE);`
#[macro_export]
macro_rules! embed_service {
    ($decl:expr) => {
        #[link_section = ".easy_svc_meta"]
        #[used]
        static EASY_SVC_META: [u8; $crate::meta::META_MAX] = $crate::meta::build_meta(&$decl).0;
    };
}
