//! How RookieClip finds and reaches its peers.
//!
//! v1 deliberately keeps this small: Tailscale is the primary path and a
//! manually pinned LAN address is the fallback. There is no multicast
//! discovery, no adapter enumeration and no candidate racing — see
//! `docs/adr/0002-transport.md` for why.

pub mod tailscale;

use std::net::Ipv4Addr;

/// A network path to a peer.
///
/// Routes are cheap to replace. A peer's identity is its `DeviceId`, which is
/// independent of any route, so switching networks never requires re-pairing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Route {
    /// A Tailscale address in the carrier-grade NAT range (`100.64.0.0/10`).
    Tailscale { ip: Ipv4Addr },
    /// A fixed address the user typed in, used when Tailscale is unavailable.
    Manual { ip: Ipv4Addr, port: u16 },
}
