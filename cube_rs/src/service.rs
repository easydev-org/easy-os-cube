// Declarative manifest for cube_rs (see easy_svc::service).
use easy_svc::proto::{IF_MEMMGR, IF_NET_REQ, IF_RNG, IF_TIMER};
use easy_svc::service::{CapDecl, InterfaceDecl, ServiceDecl};

/// Interface kind cube_rs provides to `cubectl`/zone managers.
pub const IF_CUBE_CTL: u16 = 22;
/// Interface kind of the zone spawner (init / zone manager, coreland #10).
pub const IF_CUBE_SPAWN: u16 = 23;

pub const PROVIDES: &[InterfaceDecl] = &[InterfaceDecl { kind: IF_CUBE_CTL, name: b"cube-ctl" }];
pub const REQUIRES: &[CapDecl] = &[
    CapDecl::OwnEndpoint,
    CapDecl::OwnReply,
    CapDecl::Interface(IF_NET_REQ),  // netstack: registry pull / TLS transport
    CapDecl::Interface(IF_RNG),      // virtio-rng: TLS randomness
    CapDecl::Interface(IF_TIMER),    // timer: monotonic time + sleep
    CapDecl::Interface(IF_CUBE_SPAWN), // zone spawner (optional until #10)
    CapDecl::Interface(IF_MEMMGR),   // memmgr: heap growth beyond the static arena
    CapDecl::Untyped(20),            // page-table untyped for easy-alloc heap growth
];
pub const SERVICE: ServiceDecl = ServiceDecl::new(b"cube_rs", PROVIDES, REQUIRES);

easy_svc::embed_service!(SERVICE);
