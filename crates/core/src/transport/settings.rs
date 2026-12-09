//! On-demand settings exchange on the mutually authenticated peer listener.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};

use serde::{de::DeserializeOwned, Deserialize, Serialize};

use crate::config::PortablePreferences;
use crate::Result;

use super::tls::{self, Identity, Protocol, Session};
use super::{protocol_error, Fingerprint, IO_TIMEOUT};

const MAX_SETTINGS_FRAME: usize = 4096;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingsRequest {
    Pull,
    Push(PortablePreferences),
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SettingsReply {
    Preferences(PortablePreferences),
    Applied,
}

pub(super) type Handler =
    dyn Fn(Fingerprint, SettingsRequest) -> Result<SettingsReply> + Send + Sync;

pub fn pull_settings(
    endpoint: SocketAddr,
    identity: &Identity,
    pinned: Fingerprint,
) -> Result<PortablePreferences> {
    match request(endpoint, identity, pinned, SettingsRequest::Pull)? {
        SettingsReply::Preferences(prefs) => Ok(prefs),
        SettingsReply::Applied => Err(protocol_error("expected peer settings")),
    }
}

pub fn push_settings(
    endpoint: SocketAddr,
    identity: &Identity,
    pinned: Fingerprint,
    prefs: PortablePreferences,
) -> Result<()> {
    match request(endpoint, identity, pinned, SettingsRequest::Push(prefs))? {
        SettingsReply::Applied => Ok(()),
        SettingsReply::Preferences(_) => {
            Err(protocol_error("peer did not acknowledge new settings"))
        }
    }
}

fn request(
    endpoint: SocketAddr,
    identity: &Identity,
    pinned: Fingerprint,
    request: SettingsRequest,
) -> Result<SettingsReply> {
    let socket = TcpStream::connect_timeout(&endpoint, IO_TIMEOUT)?;
    let mut session = tls::client(socket, identity, Some(pinned), Protocol::Settings)?;
    write_frame(&mut session, &request)?;
    read_frame(&mut session)
}

pub(super) fn receive(session: &mut Session, peer: Fingerprint, handler: &Handler) -> Result<()> {
    let request = read_frame(session)?;
    let reply = handler(peer, request)?;
    write_frame(session, &reply)
}

fn read_frame<T: DeserializeOwned>(stream: &mut impl Read) -> Result<T> {
    let mut length = [0; 4];
    stream.read_exact(&mut length)?;
    let length = u32::from_be_bytes(length) as usize;
    if !(1..=MAX_SETTINGS_FRAME).contains(&length) {
        return Err(protocol_error("invalid settings frame length"));
    }
    let mut bytes = vec![0; length];
    stream.read_exact(&mut bytes)?;
    Ok(serde_json::from_slice(&bytes).map_err(io::Error::other)?)
}

fn write_frame(stream: &mut impl Write, value: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
    if bytes.len() > MAX_SETTINGS_FRAME {
        return Err(protocol_error("settings frame exceeds the limit"));
    }
    stream.write_all(&(bytes.len() as u32).to_be_bytes())?;
    stream.write_all(&bytes)?;
    stream.flush()?;
    Ok(())
}
