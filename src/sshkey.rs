// SPDX-License-Identifier: MIT

//! Reading the SSH public key that gets installed on new boxes.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use sha2::{Digest, Sha256};

#[derive(Debug)]
pub struct PublicKey {
    /// The key in OpenSSH format, without its comment.
    pub openssh: String,
    /// Key type as IBM Cloud names it.
    pub kind: &'static str,
    /// `SHA256:...`, as printed by `ssh-keygen -l` and reported by IBM Cloud.
    pub fingerprint: String,
    /// A few hex digits of the fingerprint, for naming the key.
    pub short: String,
}

/// Loads `path`, or the user's default key when none is given.
pub fn load(path: Option<&Path>) -> Result<PublicKey> {
    let path = match path {
        Some(path) => path.to_path_buf(),
        None => default_path()?,
    };
    let text = fs::read_to_string(&path)
        .with_context(|| format!("reading SSH public key {}", path.display()))?;
    parse(&text).with_context(|| format!("{} is not a usable SSH public key", path.display()))
}

fn default_path() -> Result<PathBuf> {
    let home = env::var_os("HOME").ok_or_else(|| anyhow!("HOME is not set; pass --ssh-key"))?;
    let dir = Path::new(&home).join(".ssh");
    ["id_ed25519.pub", "id_rsa.pub"]
        .iter()
        .map(|name| dir.join(name))
        .find(|path| path.exists())
        .ok_or_else(|| {
            anyhow!(
                "no id_ed25519.pub or id_rsa.pub in {}; pass --ssh-key",
                dir.display()
            )
        })
}

pub fn parse(text: &str) -> Result<PublicKey> {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .ok_or_else(|| anyhow!("the file is empty"))?;
    let mut fields = line.split_whitespace();
    let (Some(algorithm), Some(encoded)) = (fields.next(), fields.next()) else {
        bail!("expected `<type> <base64 key> [comment]`");
    };
    let kind = match algorithm {
        "ssh-ed25519" => "ed25519",
        "ssh-rsa" => "rsa",
        other => bail!("IBM Cloud accepts ed25519 and rsa keys, not {other}"),
    };
    let blob = STANDARD
        .decode(encoded)
        .context("the key is not valid base64")?;
    let digest = Sha256::digest(&blob);
    Ok(PublicKey {
        openssh: format!("{algorithm} {encoded}"),
        kind,
        fingerprint: format!("SHA256:{}", STANDARD_NO_PAD.encode(digest)),
        short: digest.iter().take(4).map(|b| format!("{b:02x}")).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // A throwaway key; `ssh-keygen -lf` prints the fingerprint asserted below.
    const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMsTdxshwkpB67RJa70gLC+pX1jNhy1PvTMOMIEvmutP devclown-test\n";

    #[test]
    fn fingerprint_matches_ssh_keygen() {
        let key = parse(KEY).unwrap();
        assert_eq!(key.kind, "ed25519");
        assert_eq!(
            key.fingerprint,
            "SHA256:hkH12oCDH7vdn2t7lDbR3CcS4wGhJIgxpwxKFTyBE/A"
        );
        assert_eq!(
            key.openssh,
            "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMsTdxshwkpB67RJa70gLC+pX1jNhy1PvTMOMIEvmutP"
        );
        assert_eq!(key.short.len(), 8);
    }

    #[test]
    fn rejects_unsupported_keys() {
        assert!(parse("ecdsa-sha2-nistp256 AAAA comment").is_err());
        assert!(parse("ssh-ed25519").is_err());
        assert!(parse("\n# nothing here\n").is_err());
    }
}
