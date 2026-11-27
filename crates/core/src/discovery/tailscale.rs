//! Parsing of `tailscale status --json`.
//!
//! Only the fields RookieClip needs are modelled. Tailscale's schema is much
//! larger and changes between releases, so every field is optional here.
//!
//! RookieClip connects to peers by their `100.x` address rather than their
//! MagicDNS name: it removes a DNS dependency and avoids treating a name
//! resolution failure as "peer offline".

use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Deserialize;

use crate::error::{Error, Result};

/// Default install location of the Tailscale CLI on Windows.
#[cfg(windows)]
pub const WINDOWS_CLI: &str = r"C:\Program Files\Tailscale\tailscale.exe";

/// A peer that is online and has an IPv4 address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Peer {
    /// Tailscale's stable node key for this peer.
    pub node_key: String,
    /// Hostname Tailscale reports for the peer.
    pub host_name: String,
    /// First IPv4 address found in `TailscaleIPs`.
    pub ipv4: Ipv4Addr,
}

/// The subset of `tailscale status --json` that RookieClip reads.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Status {
    /// The local node.
    #[serde(rename = "Self", default)]
    pub this_node: Option<Node>,

    /// Peers keyed by node key. Absent or `null` when the tailnet has none.
    #[serde(rename = "Peer", default)]
    pub peers: Option<BTreeMap<String, Node>>,
}

/// One node in the tailnet.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Node {
    /// Hostname, as shown in the Tailscale UI.
    #[serde(rename = "HostName", default)]
    pub host_name: String,

    /// MagicDNS name. Kept for diagnostics only; RookieClip dials by IP.
    #[serde(rename = "DNSName", default)]
    pub dns_name: String,

    /// All addresses assigned to the node, IPv4 and IPv6 mixed together.
    #[serde(rename = "TailscaleIPs", default)]
    pub tailscale_ips: Vec<String>,

    /// Whether the node is currently reachable.
    #[serde(rename = "Online", default)]
    pub online: bool,

    /// Operating system reported by Tailscale.
    #[serde(rename = "OS", default)]
    pub os: String,
}

impl Node {
    /// The first IPv4 address in `TailscaleIPs`, if the node has one.
    pub fn ipv4(&self) -> Option<Ipv4Addr> {
        self.tailscale_ips
            .iter()
            .filter_map(|addr| addr.parse::<Ipv4Addr>().ok())
            .next()
    }
}

impl Status {
    /// Peers that are online and reachable over IPv4.
    pub fn online_peers(&self) -> Vec<Peer> {
        let Some(peers) = &self.peers else {
            return Vec::new();
        };

        peers
            .iter()
            .filter(|(_, node)| node.online)
            .filter_map(|(node_key, node)| {
                node.ipv4().map(|ipv4| Peer {
                    node_key: node_key.clone(),
                    host_name: node.host_name.clone(),
                    ipv4,
                })
            })
            .collect()
    }
}

/// Runs `tailscale status --json` and parses the result.
///
/// Tries `tailscale` from `PATH` first, then the default Windows install
/// location. Returns [`Error::TailscaleMissing`] when no CLI could be run.
pub fn read_status() -> Result<Status> {
    let mut last_error = None;

    for cli in cli_candidates() {
        match run(&cli) {
            Ok(status) => return Ok(status),
            Err(err) => last_error = Some(err),
        }
    }

    Err(last_error.unwrap_or(Error::TailscaleMissing))
}

fn cli_candidates() -> Vec<PathBuf> {
    let mut candidates = vec![PathBuf::from("tailscale")];

    #[cfg(windows)]
    candidates.push(PathBuf::from(WINDOWS_CLI));

    candidates
}

fn run(cli: &Path) -> Result<Status> {
    let output = Command::new(cli)
        .args(["status", "--json"])
        .output()
        .map_err(|_| Error::TailscaleMissing)?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();

        let message = if detail.is_empty() {
            format!("exit status {}", output.status)
        } else {
            detail.to_owned()
        };

        return Err(Error::TailscaleFailed(message));
    }

    let status = serde_json::from_slice(&output.stdout)?;
    Ok(status)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"
    {
      "Version": "1.78.1",
      "Self": {
        "HostName": "desktop",
        "DNSName": "desktop.tailnet.ts.net.",
        "TailscaleIPs": ["100.101.102.103", "fd7a:115c:a1e0::1"],
        "Online": true,
        "OS": "windows"
      },
      "Peer": {
        "nodekey:aaa": {
          "HostName": "laptop",
          "DNSName": "laptop.tailnet.ts.net.",
          "TailscaleIPs": ["100.101.102.104", "fd7a:115c:a1e0::2"],
          "Online": true,
          "OS": "windows"
        },
        "nodekey:bbb": {
          "HostName": "phone",
          "TailscaleIPs": ["100.101.102.105"],
          "Online": false,
          "OS": "android"
        },
        "nodekey:ccc": {
          "HostName": "v6only",
          "TailscaleIPs": ["fd7a:115c:a1e0::3"],
          "Online": true,
          "OS": "linux"
        }
      }
    }
    "#;

    fn parse(sample: &str) -> Status {
        serde_json::from_str(sample).expect("sample status should parse")
    }

    #[test]
    fn picks_ipv4_from_mixed_address_list() {
        let status = parse(SAMPLE);
        let peers = status.online_peers();

        assert_eq!(
            peers.len(),
            1,
            "only online peers with an IPv4 address count"
        );
        assert_eq!(peers[0].host_name, "laptop");
        assert_eq!(peers[0].node_key, "nodekey:aaa");
        assert_eq!(peers[0].ipv4.to_string(), "100.101.102.104");
    }

    #[test]
    fn tolerates_missing_peer_map() {
        let status = parse(r#"{ "Version": "1.78.1" }"#);

        assert!(status.online_peers().is_empty());
    }

    #[test]
    fn tolerates_null_peer_map() {
        let status = parse(r#"{ "Peer": null }"#);

        assert!(status.online_peers().is_empty());
    }
}
