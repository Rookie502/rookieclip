//! Use the newest channel manifest, which also lists its delta baseline.
//! Keep proxy selection local to the updater and never log signed asset URLs.

use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::sync::{mpsc::Sender, Mutex};
use std::time::Duration;

use serde::Deserialize;
use ureq::{Agent, Proxy};
use velopack::{bundle::Manifest, sources::UpdateSource, Error, VelopackAsset, VelopackAssetFeed};
use windows::Win32::Foundation::{GlobalFree, HGLOBAL};
use windows::Win32::Networking::WinHttp::{
    WinHttpGetIEProxyConfigForCurrentUser, WINHTTP_CURRENT_USER_IE_PROXY_CONFIG,
};

#[derive(Deserialize)]
struct Release {
    published_at: String,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
}

#[derive(Default)]
pub(super) struct Github {
    assets: Mutex<Vec<Asset>>,
}

fn https_proxy(value: &str) -> Option<&str> {
    if !value.contains('=') {
        return Some(value.trim()).filter(|v| !v.is_empty());
    }
    value
        .split(';')
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(scheme, _)| scheme.eq_ignore_ascii_case("https"))
        .map(|(_, proxy)| proxy.trim())
}

fn proxy() -> Result<Option<Proxy>, Error> {
    if let Some(explicit) = Proxy::try_from_env() {
        return Ok(Some(explicit));
    }
    let mut config = WINHTTP_CURRENT_USER_IE_PROXY_CONFIG::default();
    let (server, bypass) = unsafe {
        if WinHttpGetIEProxyConfigForCurrentUser(&mut config).is_err() {
            return Ok(None);
        }
        let string = |p: windows::core::PWSTR| {
            if p.is_null() {
                String::new()
            } else {
                p.to_string().unwrap_or_default()
            }
        };
        let values = (string(config.lpszProxy), string(config.lpszProxyBypass));
        for pointer in [
            config.lpszAutoConfigUrl,
            config.lpszProxy,
            config.lpszProxyBypass,
        ] {
            if !pointer.is_null() {
                let _ = GlobalFree(Some(HGLOBAL(pointer.0.cast())));
            }
        }
        values
    };
    let Some(address) = https_proxy(&server) else {
        return Ok(None);
    };
    let uri = if address.contains("://") {
        address.to_owned()
    } else {
        format!("http://{address}")
    };
    let endpoint =
        Proxy::new(&uri).map_err(|_| Error::Other("invalid Windows HTTPS proxy".into()))?;
    let mut builder = Proxy::builder(endpoint.protocol())
        .host(endpoint.host())
        .port(endpoint.port());
    for pattern in bypass
        .split(';')
        .chain(std::env::var("NO_PROXY").unwrap_or_default().split(','))
    {
        builder = builder.no_proxy(pattern.trim());
    }
    builder
        .build()
        .map(Some)
        .map_err(|_| Error::Other("invalid Windows proxy configuration".into()))
}

fn fetch(url: &str, stage: &str, seconds: u64) -> Result<ureq::Body, Error> {
    let client: Agent = Agent::config_builder()
        .https_only(true)
        .proxy(proxy()?)
        .timeout_global(Some(Duration::from_secs(seconds)))
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_per_read(Some(Duration::from_secs(30)))
        .build()
        .into();
    client
        .get(url)
        .header(
            "Accept",
            if stage == "releases" {
                "application/vnd.github+json"
            } else {
                "application/octet-stream"
            },
        )
        .call()
        .map(|response| response.into_body())
        .map_err(|error| {
            let reason = match error {
                ureq::Error::StatusCode(code) => format!("HTTP {code}"),
                ureq::Error::Timeout(_) => "timeout".into(),
                ureq::Error::Tls(_) | ureq::Error::Rustls(_) => "TLS".into(),
                _ => "connection".into(),
            };
            tracing::warn!(stage, %reason, "update request failed");
            Error::Other(format!("{stage}: {reason}"))
        })
}

impl UpdateSource for Github {
    fn get_release_feed(
        &self,
        channel: &str,
        _: &Manifest,
        _: &str,
    ) -> Result<VelopackAssetFeed, Error> {
        let repo = super::REPOSITORY
            .trim_end_matches('/')
            .strip_prefix("https://github.com/")
            .ok_or_else(|| Error::Other("invalid GitHub repository".into()))?;
        let api = format!("https://api.github.com/repos/{repo}/releases?per_page=10&page=1");
        let mut releases: Vec<Release> =
            serde_json::from_reader(fetch(&api, "releases", 30)?.into_reader().take(4 << 20))?;
        releases.sort_by(|a, b| b.published_at.cmp(&a.published_at));
        let filename = format!("releases.{channel}.json");
        let prefix = format!("https://github.com/{repo}/releases/download/");
        for release in releases {
            let Some(index) = release.assets.iter().find(|a| a.name == filename) else {
                continue;
            };
            if release
                .assets
                .iter()
                .any(|a| !a.browser_download_url.starts_with(&prefix))
            {
                return Err(Error::InvalidPackage("unexpected release URL".into()));
            }
            let feed = serde_json::from_reader(
                fetch(&index.browser_download_url, "manifest", 45)?
                    .into_reader()
                    .take(4 << 20),
            )?;
            *self.assets.lock().unwrap() = release.assets;
            return Ok(feed);
        }
        Err(Error::Other("missing Windows update channel".into()))
    }

    fn download_release_entry(
        &self,
        asset: &VelopackAsset,
        path: &Path,
        _: Option<Sender<i16>>,
    ) -> Result<(), Error> {
        let url = self
            .assets
            .lock()
            .unwrap()
            .iter()
            .find(|entry| entry.name == asset.FileName)
            .map(|entry| entry.browser_download_url.clone())
            .ok_or_else(|| Error::InvalidPackage("missing GitHub update asset".into()))?;
        let body = fetch(&url, "package", 300)?;
        let written = io::copy(
            &mut body.into_reader().take(asset.Size.saturating_add(1)),
            &mut File::create(path)?,
        )?;
        if written != asset.Size {
            return Err(Error::InvalidPackage("unexpected package length".into()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "reads the public GitHub preview feed and downloads one delta"]
    fn fetch_public_preview() {
        let source = Github::default();
        let feed = source
            .get_release_feed("win-preview", &Manifest::default(), "")
            .unwrap();
        let asset = feed
            .Assets
            .iter()
            .find(|entry| entry.Type.eq_ignore_ascii_case("delta"))
            .unwrap();
        let destination =
            std::env::temp_dir().join(format!("rookieclip-preview-{}.partial", std::process::id()));
        let downloaded = source.download_release_entry(asset, &destination, None);
        let size = destination.metadata().map(|meta| meta.len());
        let _ = std::fs::remove_file(destination);
        downloaded.unwrap();
        assert_eq!(size.unwrap(), asset.Size);
        println!("Windows preview {}: {} bytes", asset.Version, asset.Size);
    }

    #[test]
    fn accepts_shared_and_protocol_specific_windows_proxies() {
        assert_eq!(https_proxy("127.0.0.1:8888"), Some("127.0.0.1:8888"));
        assert_eq!(https_proxy("http=one:80;https=two:8080"), Some("two:8080"));
        assert_eq!(https_proxy("http=one:80"), None);
    }
}
