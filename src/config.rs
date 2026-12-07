// SPDX-License-Identifier: MIT

//! The settings `devclown config` puts on file, which the other commands
//! fall back on.

use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};

use crate::paths;

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Config {
    /// An IBM Cloud API key, for when `IBMCLOUD_API_KEY` is not set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ibm_cloud_api_key: Option<String>,
    /// The user, for when `--user` is not given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
}

impl Config {
    pub fn api_key(&self) -> Option<&str> {
        filled(&self.ibm_cloud_api_key)
    }

    pub fn user(&self) -> Option<&str> {
        filled(&self.user)
    }
}

/// A setting that is there and not blank.
fn filled(setting: &Option<String>) -> Option<&str> {
    setting
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

pub fn path() -> Result<PathBuf> {
    Ok(paths::user_dir("XDG_CONFIG_HOME", ".config")?.join("config.toml"))
}

/// The settings on file; none at all when there is no file.
pub fn load() -> Result<&'static Config> {
    static CONFIG: OnceLock<Config> = OnceLock::new();
    if let Some(config) = CONFIG.get() {
        return Ok(config);
    }
    let config = read(&path()?)?;
    Ok(CONFIG.get_or_init(|| config))
}

/// Puts the settings on file, and says where that is.
pub fn save(config: &Config) -> Result<PathBuf> {
    let path = path()?;
    write(&path, config)?;
    Ok(path)
}

fn read(path: &Path) -> Result<Config> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(Config::default()),
        Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
    };
    toml::from_str(&text).map_err(|err| {
        // Not the error as it renders itself: that quotes the line at
        // fault, which may well be the one with the API key on it.
        let line = err
            .span()
            .and_then(|span| text.get(..span.start))
            .map(|before| before.matches('\n').count() + 1);
        match line {
            Some(line) => anyhow!("{}, line {line}: {}", path.display(), err.message()),
            None => anyhow!("{}: {}", path.display(), err.message()),
        }
    })
}

fn write(path: &Path, config: &Config) -> Result<()> {
    let text = toml::to_string(config).context("rendering the settings")?;
    let text = format!("# Written by `devclown config`.\n{text}");
    if let Some(dir) = path.parent() {
        paths::create_private(dir)?;
    }

    // The file holds an API key: nobody else gets to read it, not even
    // while it is being written. It replaces the old one in one step.
    let partial = path.with_extension("toml.new");
    let written = (|| {
        match fs::remove_file(&partial) {
            Err(err) if err.kind() != ErrorKind::NotFound => return Err(err),
            _ => {}
        }
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&partial)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        fs::rename(&partial, path)
    })();
    written.with_context(|| format!("writing {}", path.display()))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    /// A directory of its own for one test, removed when the test is over.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(test: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("devclown-test-{}-{test}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            Self(dir)
        }

        fn file(&self) -> PathBuf {
            self.0.join("devclown").join("config.toml")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn keeps_settings_across_a_save() {
        let scratch = Scratch::new("round-trip");
        let saved = Config {
            ibm_cloud_api_key: Some("0123abcd-not-a-real-key".to_string()),
            user: Some("alice".to_string()),
        };
        write(&scratch.file(), &saved).unwrap();

        let text = fs::read_to_string(scratch.file()).unwrap();
        assert!(
            text.contains("ibm_cloud_api_key = \"0123abcd-not-a-real-key\"\n"),
            "{text}"
        );
        assert!(text.contains("user = \"alice\"\n"), "{text}");

        let loaded = read(&scratch.file()).unwrap();
        assert_eq!(loaded.api_key(), Some("0123abcd-not-a-real-key"));
        assert_eq!(loaded.user(), Some("alice"));
    }

    #[test]
    fn keeps_the_file_private() {
        let scratch = Scratch::new("private");
        let file = scratch.file();
        write(&file, &Config::default()).unwrap();
        assert_eq!(mode(&file), 0o600);
        assert_eq!(mode(file.parent().unwrap()), 0o700);

        // Also when it replaces one that was not.
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        write(&file, &Config::default()).unwrap();
        assert_eq!(mode(&file), 0o600);
        assert!(!file.with_extension("toml.new").exists());
    }

    #[test]
    fn leaves_out_what_is_not_set() {
        let scratch = Scratch::new("unset");
        let only_user = Config {
            ibm_cloud_api_key: None,
            user: Some("alice".to_string()),
        };
        write(&scratch.file(), &only_user).unwrap();
        let text = fs::read_to_string(scratch.file()).unwrap();
        assert!(!text.contains("ibm_cloud_api_key"), "{text}");
        assert_eq!(read(&scratch.file()).unwrap().api_key(), None);
    }

    #[test]
    fn reads_no_file_as_no_settings() {
        let scratch = Scratch::new("missing");
        let config = read(&scratch.file()).unwrap();
        assert_eq!(config.api_key(), None);
        assert_eq!(config.user(), None);
    }

    #[test]
    fn reads_what_people_write() {
        let scratch = Scratch::new("by-hand");
        fs::create_dir_all(scratch.file().parent().unwrap()).unwrap();
        fs::write(
            scratch.file(),
            "# mine\nuser = \" alice \"\nibm_cloud_api_key = \"\"\nfrom_the_future = true\n",
        )
        .unwrap();
        let config = read(&scratch.file()).unwrap();
        assert_eq!(config.user(), Some("alice"));
        assert_eq!(config.api_key(), None);
    }

    #[test]
    fn reports_a_broken_file_without_quoting_it() {
        let scratch = Scratch::new("broken");
        fs::create_dir_all(scratch.file().parent().unwrap()).unwrap();
        fs::write(
            scratch.file(),
            "user = \"alice\"\nibm_cloud_api_key = \"0123abcd-not-a-real-key\n",
        )
        .unwrap();
        let err = format!("{:#}", read(&scratch.file()).err().expect("an error"));
        assert!(err.contains("config.toml, line 2"), "{err}");
        assert!(!err.contains("0123abcd"), "{err}");
    }
}
