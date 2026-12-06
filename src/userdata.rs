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

/// Where boxes get Fedora packages from. The stock repositories ask
/// MirrorManager for a mirror, which chooses badly for IBM Cloud's addresses,
/// and IBM Cloud has no Fedora mirror of its own; so, for now, one mirror is
/// pinned.
const FEDORA_MIRROR: &str = "https://d2lzkl7pfhq30w.cloudfront.net";

/// The Fedora repositories of a box, and where a mirror keeps each under
/// `pub/fedora/linux/`: those of the image, then the rawhide ones, which
/// arrive with the packaging tools (`fedora-repos-rawhide`). Spelled out
/// because the `#baseurl=` lines in Fedora's own repo files are not all
/// current.
const FEDORA_REPOS: &[(&str, &str)] = &[
    ("fedora", "releases/$releasever/Everything/$basearch/os/"),
    ("fedora-debuginfo", "releases/$releasever/Everything/$basearch/debug/tree/"),
    ("fedora-source", "releases/$releasever/Everything/source/tree/"),
    ("updates", "updates/$releasever/Everything/$basearch/"),
    ("updates-debuginfo", "updates/$releasever/Everything/$basearch/debug/"),
    ("updates-source", "updates/$releasever/Everything/source/tree/"),
    ("updates-testing", "updates/testing/$releasever/Everything/$basearch/"),
    ("updates-testing-debuginfo", "updates/testing/$releasever/Everything/$basearch/debug/"),
    ("updates-testing-source", "updates/testing/$releasever/Everything/source/tree/"),
    ("rawhide", "development/rawhide/Everything/$basearch/os/"),
    ("rawhide-debuginfo", "development/rawhide/Everything/$basearch/debug/tree/"),
    ("rawhide-source", "development/rawhide/Everything/source/tree/"),
];

/// Where the override below goes. The repo files themselves are the
/// distribution's, under `/usr/share`; dnf lays the files in this directory
/// over them, in name order.
const MIRROR_OVERRIDE_PATH: &str = "/etc/dnf/repos.override.d/50-devclown-mirror.repo";

/// A dnf override that points the Fedora repositories at the pinned mirror.
/// Emptying `metalink` is what does the pinning: dnf prefers a metalink to a
/// base URL when a repository has both. Nothing else about a repository
/// changes, so the ones that are off stay off; and a section for a
/// repository that is not there (yet) is passed over.
fn mirror_override() -> String {
    let mut text = String::from("# Written by devclown: use one fixed mirror instead of asking MirrorManager.\n");
    for (id, path) in FEDORA_REPOS {
        text.push_str(&format!(
            "\n[{id}]\nbaseurl={FEDORA_MIRROR}/pub/fedora/linux/{path}\nmetalink=\n"
        ));
    }
    text
}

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
        "DEV_USER={}\nDATA_GB={}\nSCRATCH_DISKS={}\nDATA_LABEL={DATA_LABEL}\nSCRATCH_LABEL={SCRATCH_LABEL}\n\
         FEDORA_MIRROR={FEDORA_MIRROR}\n",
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
            file(MIRROR_OVERRIDE_PATH, "0644", &mirror_override()),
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
            "DEV_USER=alice\nDATA_GB=500\nSCRATCH_DISKS=1\nDATA_LABEL=devclown-data\nSCRATCH_LABEL=devclown-scratch\n\
             FEDORA_MIRROR=https://d2lzkl7pfhq30w.cloudfront.net\n"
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

    #[test]
    fn pins_the_fedora_mirror() {
        let (_, config) = rendered();
        let text = content(&config, "/etc/dnf/repos.override.d/50-devclown-mirror.repo");

        // Each section: the repository's ID, then its settings in order.
        let sections: Vec<Vec<&str>> = text
            .split("\n[")
            .skip(1)
            .map(|section| section.lines().filter(|line| !line.is_empty()).collect())
            .collect();
        let ids: Vec<&str> = sections.iter().map(|section| section[0]).collect();
        assert_eq!(
            ids,
            [
                "fedora]",
                "fedora-debuginfo]",
                "fedora-source]",
                "updates]",
                "updates-debuginfo]",
                "updates-source]",
                "updates-testing]",
                "updates-testing-debuginfo]",
                "updates-testing-source]",
                "rawhide]",
                "rawhide-debuginfo]",
                "rawhide-source]",
            ]
        );
        for section in &sections {
            let [_, baseurl, metalink] = section[..] else {
                panic!("unexpected settings in {section:?}");
            };
            assert!(
                baseurl.starts_with("baseurl=https://d2lzkl7pfhq30w.cloudfront.net/pub/fedora/linux/"),
                "{baseurl}"
            );
            assert!(baseurl.ends_with('/'), "{baseurl}");
            // Without this dnf would go on asking MirrorManager.
            assert_eq!(metalink, "metalink=");
        }

        assert!(text.contains(
            "[updates]\nbaseurl=https://d2lzkl7pfhq30w.cloudfront.net/pub/fedora/linux/updates/$releasever/Everything/$basearch/\n"
        ));
        // Not the `SRPMS/` of Fedora's commented-out base URLs, which is gone.
        assert!(text.contains("/updates/$releasever/Everything/source/tree/\n"));
        assert!(text.contains("/updates/testing/$releasever/Everything/source/tree/\n"));
    }
}
