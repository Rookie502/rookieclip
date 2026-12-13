//! Parsing of `tailscale status --json`.
//!
//! Only the fields RookieClip needs are modelled. Tailscale's schema is much
//! larger and changes between releases, so every field is optional here.
//!
//! RookieClip connects to peers by their `100.x` address rather than their
//! MagicDNS name: it removes a DNS dependency and avoids treating a name
//! resolution failure as "peer offline".

use std::collections::BTreeMap;
use std::io::Read;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::error::{Error, Result};

/// A peer that is online and has an IPv4 address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Peer {
    /// Tailscale's current public node key.
    pub node_key: String,
    /// Stable Tailscale device ID, independent of key rotation and IP.
    pub node_id: String,
    /// Hostname Tailscale reports for the peer.
    pub host_name: String,
    /// First IPv4 address found in `TailscaleIPs`.
    pub ipv4: Ipv4Addr,
}

/// The subset of `tailscale status --json` that RookieClip reads.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Status {
    #[serde(rename = "BackendState", default)]
    pub backend_state: String,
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
    #[serde(rename = "ID", default)]
    pub id: String,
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
                    node_id: node.id.clone(),
                    host_name: node.host_name.clone(),
                    ipv4,
                })
            })
            .collect()
    }

    /// Interface address on which the Tailscale-only service can bind.
    pub fn local_address(&self) -> Result<Ipv4Addr> {
        if self.backend_state != "Running" {
            return Err(Error::TailscaleFailed(format!(
                "Tailscale is not running ({})",
                self.backend_state,
            )));
        }
        self.this_node
            .as_ref()
            .and_then(Node::ipv4)
            .filter(|&address| is_tailnet_ipv4(address))
            .ok_or_else(|| Error::TailscaleFailed("no local Tailscale IPv4 address".into()))
    }
}

/// Whether an address is in the configured Tailscale IPv4 range.
pub fn is_tailnet_ipv4(ip: Ipv4Addr) -> bool {
    let [first, second, ..] = ip.octets();
    first == 100 && (64..=127).contains(&second)
}

/// Runs `tailscale status --json` and parses the result.
///
/// Honors the configured CLI, with the Windows installation and PATH as defaults.
pub fn read_status() -> Result<Status> {
    if let Some(cli) = std::env::var_os("ROOKIECLIP_TAILSCALE_CLI").filter(|path| !path.is_empty())
    {
        return run(Path::new(&cli));
    }
    let mut last_error = None;

    for cli in cli_candidates() {
        match run(&cli) {
            Ok(status) => return Ok(status),
            Err(Error::TailscaleAccessDenied) => return Err(Error::TailscaleAccessDenied),
            Err(Error::TailscaleMissing) => {}
            Err(err) => last_error = Some(err),
        }
    }

    Err(last_error.unwrap_or(Error::TailscaleMissing))
}

fn cli_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::with_capacity(5);
    #[cfg(windows)]
    if let Some(program_files) = std::env::var_os("ProgramW6432")
        .or_else(|| std::env::var_os("ProgramFiles"))
        .filter(|path| !path.is_empty())
    {
        candidates.push(
            PathBuf::from(program_files)
                .join("Tailscale")
                .join("tailscale.exe"),
        );
    }
    candidates.push(PathBuf::from("tailscale"));
    #[cfg(target_os = "macos")]
    {
        candidates.extend(macos_bundle_cli());
        if let Some(prefix) = std::env::var_os("HOMEBREW_PREFIX").filter(|path| !path.is_empty()) {
            candidates.push(PathBuf::from(prefix).join("bin").join("tailscale"));
        }
        // Finder launches with a shorter PATH than an interactive terminal.
        candidates.extend([
            PathBuf::from("/usr/local/bin/tailscale"),
            PathBuf::from("/opt/homebrew/bin/tailscale"),
        ]);
    }
    candidates
}

#[cfg(target_os = "macos")]
fn macos_bundle_cli() -> Option<PathBuf> {
    use std::ffi::{c_char, CStr, OsStr};
    use std::os::unix::ffi::OsStrExt;

    unsafe extern "C" {
        fn rc_tailscale_bundle_path(path: *mut c_char, capacity: usize) -> bool;
    }

    let mut path = [0u8; 4096];
    if !unsafe { rc_tailscale_bundle_path(path.as_mut_ptr().cast(), path.len()) } {
        return None;
    }
    let path = CStr::from_bytes_until_nul(&path).ok()?;
    Some(PathBuf::from(OsStr::from_bytes(path.to_bytes())))
}

fn run(cli: &Path) -> Result<Status> {
    let mut command = Command::new(cli);
    #[cfg(target_os = "macos")]
    command.env("TAILSCALE_BE_CLI", "1");
    let mut child = command
        .args(["status", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::NotFound {
                Error::TailscaleMissing
            } else {
                Error::TailscaleFailed(err.to_string())
            }
        })?;
    let stdout = child.stdout.take().expect("stdout is piped");
    let stderr = child.stderr.take().expect("stderr is piped");
    let stdout = thread::spawn(move || read_pipe(stdout));
    let stderr = thread::spawn(move || read_pipe(stderr));
    let deadline = Instant::now() + Duration::from_secs(3);
    let exit = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            status => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(Error::TailscaleFailed(status.err().map_or_else(
                    || "status timed out".into(),
                    |error| error.to_string(),
                )));
            }
        }
    };
    let wait_pipe = |result: thread::Result<std::io::Result<Vec<u8>>>| {
        result.map_err(|_| std::io::Error::other("could not read Tailscale output"))?
    };
    let stdout = wait_pipe(stdout.join())?;
    let stderr = wait_pipe(stderr.join())?;
    let exit = exit?;
    if !exit.success() {
        let stderr = String::from_utf8_lossy(&stderr);
        let detail = stderr.trim();
        let lower = detail.to_ascii_lowercase();
        if lower.contains("tailscaled")
            && (lower.contains("access is denied")
                || lower.contains("permission denied")
                || detail.contains("拒绝访问"))
        {
            return Err(Error::TailscaleAccessDenied);
        }
        let message = if detail.is_empty() {
            format!("exit status {exit}")
        } else {
            detail.to_owned()
        };
        return Err(Error::TailscaleFailed(message));
    }
    Ok(serde_json::from_slice(&stdout)?)
}

fn read_pipe(mut source: impl Read) -> std::io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    source.read_to_end(&mut bytes)?;
    Ok(bytes)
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
