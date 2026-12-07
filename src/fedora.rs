// SPDX-License-Identifier: MIT

//! Finding and fetching Fedora Cloud images.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use indicatif::{ProgressBar, ProgressStyle};
use reqwest::blocking::Client;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::arch::Arch;
use crate::paths;

/// Fedora's machine-readable list of every published image.
const RELEASES_URL: &str = "https://fedoraproject.org/releases.json";

/// Transfers of the whole image get a much longer leash than API calls.
pub const TRANSFER_TIMEOUT: Duration = Duration::from_secs(2 * 60 * 60);

#[derive(Debug, Deserialize)]
struct Entry {
    version: String,
    arch: String,
    link: String,
    variant: String,
    subvariant: String,
    sha256: Option<String>,
    size: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudImage {
    pub release: u32,
    pub url: String,
    pub filename: String,
    pub sha256: String,
    pub size: u64,
}

/// Looks up the Cloud Base "Generic" qcow2 image for `release`, or for the
/// newest stable release when none is given.
pub fn resolve(http: &Client, arch: Arch, release: Option<u32>) -> Result<CloudImage> {
    let entries: Vec<Entry> = http
        .get(RELEASES_URL)
        .send()
        .and_then(|response| response.error_for_status())
        .and_then(|response| response.json())
        .with_context(|| format!("fetching {RELEASES_URL}"))?;
    select(&entries, arch, release)
}

fn select(entries: &[Entry], arch: Arch, release: Option<u32>) -> Result<CloudImage> {
    let found = entries
        .iter()
        .filter(|e| e.variant == "Cloud" && e.subvariant == "Cloud_Base" && e.arch == arch.fedora())
        .filter_map(|e| {
            // Pre-releases are listed as e.g. "45 Beta"; only plain numbers count.
            let number: u32 = e.version.parse().ok()?;
            let filename = e.link.rsplit('/').next()?;
            let generic =
                filename.starts_with("Fedora-Cloud-Base-Generic-") && filename.ends_with(".qcow2");
            (generic && release.is_none_or(|wanted| wanted == number)).then_some((number, e))
        })
        .max_by_key(|(number, _)| *number);

    let Some((number, entry)) = found else {
        match release {
            Some(release) => bail!(
                "Fedora {release} has no Cloud Base Generic qcow2 image for {} in {RELEASES_URL}",
                arch.fedora()
            ),
            None => bail!(
                "no Cloud Base Generic qcow2 image for {} in {RELEASES_URL}",
                arch.fedora()
            ),
        }
    };
    let filename = entry
        .link
        .rsplit('/')
        .next()
        .unwrap_or_default()
        .to_string();
    let incomplete = || anyhow!("{RELEASES_URL} has no checksum or size for {filename}");
    Ok(CloudImage {
        release: number,
        url: entry.link.clone(),
        sha256: entry.sha256.clone().ok_or_else(incomplete)?.to_lowercase(),
        size: entry
            .size
            .as_deref()
            .and_then(|size| size.parse().ok())
            .ok_or_else(incomplete)?,
        filename,
    })
}

/// Downloads the image into the user's cache, or reuses a copy already
/// there. Either way the result has been checked against Fedora's checksum.
pub fn download(http: &Client, image: &CloudImage) -> Result<PathBuf> {
    let dir = cache_dir()?;
    fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let path = dir.join(&image.filename);

    if fs::metadata(&path).is_ok_and(|meta| meta.len() == image.size) {
        if sha256_file(&path)? == image.sha256 {
            return Ok(path);
        }
        eprintln!("cached {} is corrupt, downloading again", path.display());
    }

    let partial = dir.join(format!("{}.part", image.filename));
    let mut response = http
        .get(&image.url)
        .timeout(TRANSFER_TIMEOUT)
        .send()
        .and_then(|response| response.error_for_status())
        .with_context(|| format!("downloading {}", image.url))?;
    let mut file =
        File::create(&partial).with_context(|| format!("creating {}", partial.display()))?;
    let progress = transfer_bar(image.size, "downloading");
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        let n = response
            .read(&mut buffer)
            .with_context(|| format!("downloading {}", image.url))?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
        file.write_all(&buffer[..n])
            .with_context(|| format!("writing {}", partial.display()))?;
        progress.inc(n as u64);
    }
    progress.finish_and_clear();
    file.sync_all()?;

    let actual = hex(&hasher.finalize());
    if actual != image.sha256 {
        fs::remove_file(&partial).ok();
        bail!(
            "{} does not match Fedora's checksum (expected {}, got {actual})",
            image.url,
            image.sha256
        );
    }
    fs::rename(&partial, &path).with_context(|| format!("creating {}", path.display()))?;
    Ok(path)
}

fn cache_dir() -> Result<PathBuf> {
    paths::user_dir("XDG_CACHE_HOME", ".cache")
}

fn sha256_file(path: &Path) -> Result<String> {
    let mut file = File::open(path).with_context(|| format!("reading {}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        let n = file
            .read(&mut buffer)
            .with_context(|| format!("reading {}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Ok(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A progress bar for moving `size` bytes.
pub fn transfer_bar(size: u64, verb: &str) -> ProgressBar {
    let bar = ProgressBar::new(size).with_message(verb.to_string());
    if let Ok(style) = ProgressStyle::with_template(
        "{msg} {bar:30} {bytes}/{total_bytes} ({bytes_per_sec}, {eta} left)",
    ) {
        bar.set_style(style);
    }
    bar
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(version: &str, arch: &str, subvariant: &str, file: &str) -> Entry {
        Entry {
            version: version.to_string(),
            arch: arch.to_string(),
            link: format!("https://download.example/pub/{file}"),
            variant: "Cloud".to_string(),
            subvariant: subvariant.to_string(),
            sha256: Some("ABCDEF".to_string()),
            size: Some("606732288".to_string()),
        }
    }

    fn fixture() -> Vec<Entry> {
        vec![
            entry(
                "44",
                "x86_64",
                "Cloud_Base",
                "Fedora-Cloud-Base-Generic-44-1.7.x86_64.qcow2",
            ),
            entry(
                "45",
                "x86_64",
                "Cloud_Base",
                "Fedora-Cloud-Base-AmazonEC2-45-1.4.x86_64.raw.xz",
            ),
            entry(
                "45",
                "x86_64",
                "Cloud_Base",
                "Fedora-Cloud-Base-Generic-45-1.4.x86_64.qcow2",
            ),
            entry(
                "45",
                "x86_64",
                "Cloud_Base_UKI",
                "Fedora-Cloud-Base-UEFI-UKI-45-1.4.x86_64.qcow2",
            ),
            entry(
                "45",
                "s390x",
                "Cloud_Base",
                "Fedora-Cloud-Base-Generic-45-1.4.s390x.qcow2",
            ),
            entry(
                "46 Beta",
                "x86_64",
                "Cloud_Base",
                "Fedora-Cloud-Base-Generic-46_Beta-1.2.x86_64.qcow2",
            ),
        ]
    }

    #[test]
    fn picks_newest_stable_release() {
        let image = select(&fixture(), Arch::X86_64, None).unwrap();
        assert_eq!(image.release, 45);
        assert_eq!(
            image.filename,
            "Fedora-Cloud-Base-Generic-45-1.4.x86_64.qcow2"
        );
        assert_eq!(image.sha256, "abcdef");
        assert_eq!(image.size, 606732288);
    }

    #[test]
    fn picks_requested_release() {
        let image = select(&fixture(), Arch::X86_64, Some(44)).unwrap();
        assert_eq!(
            image.filename,
            "Fedora-Cloud-Base-Generic-44-1.7.x86_64.qcow2"
        );
        assert!(select(&fixture(), Arch::X86_64, Some(46)).is_err());
        assert!(select(&fixture(), Arch::X86_64, Some(12)).is_err());
    }

    #[test]
    fn parses_published_metadata() {
        let json = r#"[{"version":"45","arch":"x86_64","link":"https://download.fedoraproject.org/pub/fedora/linux/releases/45/Cloud/x86_64/images/Fedora-Cloud-Base-Generic-45-1.4.x86_64.qcow2","variant":"Cloud","subvariant":"Cloud_Base","sha256":"50bdc5e70f6a24f540932d15411c1c6ae9fcfa40fb990d876d83c5cc823b2ad0","size":"606732288"}]"#;
        let entries: Vec<Entry> = serde_json::from_str(json).unwrap();
        let image = select(&entries, Arch::X86_64, None).unwrap();
        assert_eq!(image.release, 45);
        assert!(
            image
                .url
                .ends_with("/Fedora-Cloud-Base-Generic-45-1.4.x86_64.qcow2")
        );
    }
}
