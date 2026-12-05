// SPDX-License-Identifier: MIT

//! The cloud-init user-data that turns a stock Fedora Cloud image into a
//! dev box. The scripts themselves live in `guest/`.

use serde_json::{Value, json};

const DATA_LABEL: &str = "devclown-data";
const SCRATCH_LABEL: &str = "devclown-scratch";

const STORAGE: &str = include_str!("../guest/devclown-storage");
const STORAGE_UNIT: &str = include_str!("../guest/devclown-storage.service");
const FIRSTBOOT: &str = include_str!("../guest/devclown-firstboot");

/// Anthropic's package repository, as given in the Claude Code setup
/// documentation; `claude-code` is not packaged in Fedora.
const CLAUDE_REPO: &str = "\
[claude-code]
name=Claude Code
baseurl=https://downloads.claude.ai/claude-code/rpm/stable
enabled=1
gpgcheck=1
gpgkey=https://downloads.claude.ai/keys/claude-code.asc
";

/// What the guest scripts need to know about the box they run on.
pub struct Guest<'a> {
    /// The account to set up in place of the image's default user; its home
    /// goes on the data volume.
    pub user: &'a str,
    /// Size of the data volume, which is how the guest tells it apart from
    /// instance storage.
    pub data_gb: u64,
    /// Number of instance storage disks the profile comes with.
    pub scratch_disks: usize,
}

/// Renders the user-data document. It is JSON under a `#cloud-config`
/// header: JSON is valid YAML, and unlike hand-written YAML it cannot
/// mangle the embedded scripts.
pub fn render(guest: &Guest) -> String {
    let conf = format!(
        "DEV_USER={}\nDATA_GB={}\nSCRATCH_DISKS={}\nDATA_LABEL={DATA_LABEL}\nSCRATCH_LABEL={SCRATCH_LABEL}\n",
        guest.user, guest.data_gb, guest.scratch_disks
    );
    let file = |path: &str, permissions: &str, content: &str| -> Value {
        json!({"path": path, "permissions": permissions, "content": content})
    };
    let config = json!({
        // Laid over the image's default user (`fedora`): the same groups,
        // sudo rights and SSH keys, under the user's own name.
        "user": {"name": guest.user},
        // IBM Cloud's vendor-data opens root login over SSH; the account
        // above has sudo, so shut it again as the image itself would.
        "disable_root": true,
        "write_files": [
            file("/etc/devclown/devclown.conf", "0644", &conf),
            file("/usr/local/sbin/devclown-storage", "0755", STORAGE),
            file("/usr/local/sbin/devclown-firstboot", "0755", FIRSTBOOT),
            file("/etc/systemd/system/devclown-storage.service", "0644", STORAGE_UNIT),
            file("/etc/yum.repos.d/claude-code.repo", "0644", CLAUDE_REPO),
        ],
        "runcmd": [["/usr/local/sbin/devclown-firstboot"]],
        // Reboot into whatever the upgrade installed, but only if
        // provisioning got all the way through.
        "power_state": {
            "mode": "reboot",
            "message": "devclown provisioning finished, rebooting",
            "condition": "test -e /etc/devclown/provisioned",
        },
    });
    format!("#cloud-config\n{config:#}\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rendered() -> (String, Value) {
        let text = render(&Guest {
            user: "alice",
            data_gb: 500,
            scratch_disks: 1,
        });
        let body = text.strip_prefix("#cloud-config\n").expect("cloud-config header");
        let config = serde_json::from_str(body).expect("JSON body");
        (text, config)
    }

    fn content<'a>(config: &'a Value, path: &str) -> &'a str {
        config["write_files"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["path"] == path)
            .unwrap_or_else(|| panic!("{path} is not written"))["content"]
            .as_str()
            .unwrap()
    }

    #[test]
    fn fits_ibm_cloud_limit() {
        // IBM Cloud caps user-data at 64 KB.
        assert!(rendered().0.len() < 60_000);
    }

    #[test]
    fn carries_guest_configuration() {
        let (_, config) = rendered();
        assert_eq!(
            content(&config, "/etc/devclown/devclown.conf"),
            "DEV_USER=alice\nDATA_GB=500\nSCRATCH_DISKS=1\nDATA_LABEL=devclown-data\nSCRATCH_LABEL=devclown-scratch\n"
        );
        assert_eq!(config["user"], json!({"name": "alice"}));
        assert_eq!(config["disable_root"], true);
        assert_eq!(config["runcmd"][0][0], "/usr/local/sbin/devclown-firstboot");
        assert_eq!(config["power_state"]["mode"], "reboot");
    }

    #[test]
    fn embeds_scripts_verbatim() {
        let (_, config) = rendered();
        let storage = &config["write_files"][1];
        assert_eq!(storage["permissions"], "0755");
        assert_eq!(content(&config, "/usr/local/sbin/devclown-storage"), STORAGE);

        let firstboot = content(&config, "/usr/local/sbin/devclown-firstboot");
        assert!(firstboot.starts_with("#!/bin/bash\n"));
        assert!(firstboot.contains("compress=zstd:1,noatime,nofail"));
        assert!(firstboot.contains("dnf -y swap nano-default-editor vim-default-editor"));
        assert!(content(&config, "/etc/yum.repos.d/claude-code.repo").contains("gpgcheck=1"));
    }
}
