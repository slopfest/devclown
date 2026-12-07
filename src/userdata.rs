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
    (
        "fedora-debuginfo",
        "releases/$releasever/Everything/$basearch/debug/tree/",
    ),
    (
        "fedora-source",
        "releases/$releasever/Everything/source/tree/",
    ),
    ("updates", "updates/$releasever/Everything/$basearch/"),
    (
        "updates-debuginfo",
        "updates/$releasever/Everything/$basearch/debug/",
    ),
    (
        "updates-source",
        "updates/$releasever/Everything/source/tree/",
    ),
    (
        "updates-testing",
        "updates/testing/$releasever/Everything/$basearch/",
    ),
    (
        "updates-testing-debuginfo",
        "updates/testing/$releasever/Everything/$basearch/debug/",
    ),
    (
        "updates-testing-source",
        "updates/testing/$releasever/Everything/source/tree/",
    ),
    ("rawhide", "development/rawhide/Everything/$basearch/os/"),
    (
        "rawhide-debuginfo",
        "development/rawhide/Everything/$basearch/debug/tree/",
    ),
    (
        "rawhide-source",
        "development/rawhide/Everything/source/tree/",
    ),
];

/// Where mock's chroots get CentOS Stream from: CentOS's own mirror, as the
/// Fedora one does not carry it.
const CENTOS_MIRROR: &str = "https://mirror.stream.centos.org";

/// One of mock's templates (`/etc/mock/templates/`), and the repositories in
/// it with where a mirror keeps each.
type MockTemplate = (&'static str, &'static [(&'static str, &'static str)]);

/// EPEL in mock's templates, under `pub/epel/` of the Fedora mirror. EPEL 10
/// has a tree for every minor release, and which of them a chroot is to use
/// changes as releases come out; `10`, `10s` and `10z` are the names that
/// move along with that.
const MOCK_EPEL: &[MockTemplate] = &[
    (
        "epel-8.tpl",
        &[
            ("epel", "$releasever/Everything/$basearch/"),
            ("epel-debuginfo", "$releasever/Everything/$basearch/debug/"),
            ("epel-source", "$releasever/Everything/source/tree/"),
            ("epel-testing", "testing/$releasever/Everything/$basearch/"),
            (
                "epel-testing-debuginfo",
                "testing/$releasever/Everything/$basearch/debug/",
            ),
            (
                "epel-testing-source",
                "testing/$releasever/Everything/source/tree/",
            ),
            ("epel-modular", "$releasever/Modular/$basearch/"),
            (
                "epel-modular-debuginfo",
                "$releasever/Modular/$basearch/debug/",
            ),
            ("epel-modular-source", "$releasever/Modular/source/tree/"),
        ],
    ),
    (
        "epel-9.tpl",
        &[
            ("epel", "$releasever/Everything/$basearch/"),
            ("epel-debuginfo", "$releasever/Everything/$basearch/debug/"),
            ("epel-source", "$releasever/Everything/source/tree/"),
            ("epel-testing", "testing/$releasever/Everything/$basearch/"),
            (
                "epel-testing-debuginfo",
                "testing/$releasever/Everything/$basearch/debug/",
            ),
            (
                "epel-testing-source",
                "testing/$releasever/Everything/source/tree/",
            ),
        ],
    ),
    (
        "epel-next-9.tpl",
        &[
            ("epel-next", "next/$releasever/Everything/$basearch/"),
            (
                "epel-next-debuginfo",
                "next/$releasever/Everything/$basearch/debug/",
            ),
            (
                "epel-next-source",
                "next/$releasever/Everything/source/tree/",
            ),
            (
                "epel-next-testing",
                "testing/next/$releasever/Everything/$basearch/",
            ),
            (
                "epel-next-testing-debuginfo",
                "testing/next/$releasever/Everything/$basearch/debug/",
            ),
            (
                "epel-next-testing-source",
                "testing/next/$releasever/Everything/source/tree/",
            ),
        ],
    ),
    (
        "epel-10.tpl",
        &[
            ("epel", "10/Everything/$basearch/"),
            ("epel-testing", "testing/10/Everything/$basearch/"),
        ],
    ),
    (
        "epel-10s.tpl",
        &[
            ("epel", "10s/Everything/$basearch/"),
            ("epel-testing", "testing/10s/Everything/$basearch/"),
        ],
    ),
    (
        "epel-z-10.tpl",
        &[
            ("epel", "10z/Everything/$basearch/"),
            ("epel-testing", "testing/10z/Everything/$basearch/"),
        ],
    ),
];

/// CentOS Stream in mock's templates, on the CentOS mirror, and its
/// Hyperscale SIG, whose templates are those of `mock-centos-sig-configs`.
const MOCK_CENTOS: &[MockTemplate] = &[
    (
        "centos-stream-9.tpl",
        &[
            ("baseos", "$releasever-stream/BaseOS/$basearch/os/"),
            ("appstream", "$releasever-stream/AppStream/$basearch/os/"),
            ("crb", "$releasever-stream/CRB/$basearch/os/"),
            (
                "highavailability",
                "$releasever-stream/HighAvailability/$basearch/os/",
            ),
            ("nfv", "$releasever-stream/NFV/$basearch/os/"),
            ("rt", "$releasever-stream/RT/$basearch/os/"),
            (
                "resilientstorage",
                "$releasever-stream/ResilientStorage/$basearch/os/",
            ),
            (
                "extras-common",
                "SIGs/$releasever-stream/extras/$basearch/extras-common/",
            ),
        ],
    ),
    (
        "centos-stream-10.tpl",
        &[
            ("baseos", "$releasever-stream/BaseOS/$basearch/os/"),
            (
                "baseos-debuginfo",
                "$releasever-stream/BaseOS/$basearch/debug/tree/",
            ),
            ("baseos-source", "$releasever-stream/BaseOS/source/tree/"),
            ("appstream", "$releasever-stream/AppStream/$basearch/os/"),
            (
                "appstream-debuginfo",
                "$releasever-stream/AppStream/$basearch/debug/tree/",
            ),
            (
                "appstream-source",
                "$releasever-stream/AppStream/source/tree/",
            ),
            ("crb", "$releasever-stream/CRB/$basearch/os/"),
            (
                "crb-debuginfo",
                "$releasever-stream/CRB/$basearch/debug/tree/",
            ),
            ("crb-source", "$releasever-stream/CRB/source/tree/"),
            (
                "extras-common",
                "SIGs/$releasever-stream/extras/$basearch/extras-common/",
            ),
        ],
    ),
    (
        "centos-stream-hyperscale.tpl",
        &[(
            "Stream-hyperscale",
            "SIGs/$releasever-stream/hyperscale/$basearch/packages-main/",
        )],
    ),
    (
        "centos-stream-hyperscale-experimental.tpl",
        &[(
            "Stream-hyperscale-experimental",
            "SIGs/$releasever-stream/hyperscale/$basearch/packages-experimental/",
        )],
    ),
    (
        "centos-stream-hyperscale-facebook.tpl",
        &[(
            "Stream-hyperscale-facebook",
            "SIGs/$releasever-stream/hyperscale/$basearch/packages-facebook/",
        )],
    ),
    (
        "centos-stream-hyperscale-spin.tpl",
        &[(
            "Stream-hyperscale-spin",
            "SIGs/$releasever-stream/hyperscale/$basearch/packages-spin/",
        )],
    ),
];

/// Where the mirrors for mock are listed for the first-boot script.
const MOCK_MIRRORS_PATH: &str = "/etc/devclown/mock-mirrors";

/// The mirrors for mock. Its chroots do not use the system's repositories:
/// theirs are written into its templates, and ask MirrorManager just the
/// same. This lists what to use instead, a line per repository: template,
/// repository, base URL. The first-boot script edits the templates to match;
/// a line for a repository that a template does not have changes nothing.
fn mock_mirrors() -> String {
    let mut lines = Vec::new();
    // mock's templates for Fedora name the repositories as Fedora itself
    // does, except that the rawhide one calls its own `fedora`.
    for (id, path) in FEDORA_REPOS {
        let (template, repo) = match id.strip_prefix("rawhide") {
            Some(rest) => ("fedora-rawhide.tpl", format!("fedora{rest}")),
            None => ("fedora-branched.tpl", id.to_string()),
        };
        lines.push(format!(
            "{template} {repo} {FEDORA_MIRROR}/pub/fedora/linux/{path}\n"
        ));
    }
    for (root, templates) in [
        (format!("{FEDORA_MIRROR}/pub/epel"), MOCK_EPEL),
        (CENTOS_MIRROR.to_string(), MOCK_CENTOS),
    ] {
        for (template, repos) in templates {
            for (repo, path) in *repos {
                lines.push(format!("{template} {repo} {root}/{path}\n"));
            }
        }
    }
    lines.concat()
}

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
    let mut text = String::from(
        "# Written by devclown: use one fixed mirror instead of asking MirrorManager.\n",
    );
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
            file(MOCK_MIRRORS_PATH, "0644", &mock_mirrors()),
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
        let body = text
            .strip_prefix("#cloud-config\n")
            .expect("cloud-config header");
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
        assert_eq!(
            content(&config, "/usr/local/sbin/devclown-storage"),
            STORAGE
        );

        let firstboot = content(&config, "/usr/local/sbin/devclown-firstboot");
        assert!(firstboot.starts_with("#!/bin/bash\n"));
        assert!(firstboot.contains("compress=zstd:1,noatime,nofail"));
        assert!(firstboot.contains("dnf -y swap nano-default-editor vim-default-editor"));
        // The Hyperscale templates listed for mock come with this package.
        assert!(firstboot.contains(" mock-centos-sig-configs "));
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
                baseurl
                    .starts_with("baseurl=https://d2lzkl7pfhq30w.cloudfront.net/pub/fedora/linux/"),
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

    #[test]
    fn lists_mirrors_for_mock() {
        const FEDORA: &str = "https://d2lzkl7pfhq30w.cloudfront.net/pub";
        const CENTOS: &str = "https://mirror.stream.centos.org";

        let (_, config) = rendered();
        let text = content(&config, "/etc/devclown/mock-mirrors");
        assert!(text.ends_with('\n'));

        let mut seen = std::collections::HashSet::new();
        let mut templates = std::collections::BTreeSet::new();
        for line in text.lines() {
            // What the first-boot script splits a line into.
            let fields: Vec<&str> = line.split_whitespace().collect();
            let [template, repo, url] = fields[..] else {
                panic!("not three fields: {line:?}");
            };
            assert!(template.ends_with(".tpl"), "{line}");
            assert!(seen.insert((template, repo)), "listed twice: {line}");
            assert!(url.ends_with('/'), "{line}");
            // CentOS Stream is on its own mirror, and nothing else is.
            let on_centos = url.starts_with(&format!("{CENTOS}/"));
            let on_fedora = url.starts_with(&format!("{FEDORA}/"));
            assert_eq!(on_centos, template.starts_with("centos-stream-"), "{line}");
            assert_eq!(on_fedora, !on_centos, "{line}");
            templates.insert(template);
        }
        assert_eq!(templates.len(), 14, "{templates:?}");

        for wanted in [
            format!(
                "fedora-branched.tpl updates {FEDORA}/fedora/linux/updates/$releasever/Everything/$basearch/"
            ),
            format!(
                "fedora-branched.tpl fedora-source {FEDORA}/fedora/linux/releases/$releasever/Everything/source/tree/"
            ),
            // mock's rawhide template calls rawhide `fedora`.
            format!(
                "fedora-rawhide.tpl fedora {FEDORA}/fedora/linux/development/rawhide/Everything/$basearch/os/"
            ),
            format!(
                "fedora-rawhide.tpl fedora-debuginfo {FEDORA}/fedora/linux/development/rawhide/Everything/$basearch/debug/tree/"
            ),
            format!("epel-8.tpl epel-modular {FEDORA}/epel/$releasever/Modular/$basearch/"),
            format!(
                "epel-9.tpl epel-testing-source {FEDORA}/epel/testing/$releasever/Everything/source/tree/"
            ),
            format!(
                "epel-next-9.tpl epel-next-testing {FEDORA}/epel/testing/next/$releasever/Everything/$basearch/"
            ),
            format!("epel-10.tpl epel {FEDORA}/epel/10/Everything/$basearch/"),
            format!("epel-10s.tpl epel-testing {FEDORA}/epel/testing/10s/Everything/$basearch/"),
            format!("epel-z-10.tpl epel {FEDORA}/epel/10z/Everything/$basearch/"),
            format!("centos-stream-9.tpl rt {CENTOS}/$releasever-stream/RT/$basearch/os/"),
            format!(
                "centos-stream-10.tpl crb-debuginfo {CENTOS}/$releasever-stream/CRB/$basearch/debug/tree/"
            ),
            format!(
                "centos-stream-10.tpl extras-common {CENTOS}/SIGs/$releasever-stream/extras/$basearch/extras-common/"
            ),
            format!(
                "centos-stream-hyperscale.tpl Stream-hyperscale \
                 {CENTOS}/SIGs/$releasever-stream/hyperscale/$basearch/packages-main/"
            ),
            format!(
                "centos-stream-hyperscale-facebook.tpl Stream-hyperscale-facebook \
                 {CENTOS}/SIGs/$releasever-stream/hyperscale/$basearch/packages-facebook/"
            ),
        ] {
            assert!(text.lines().any(|line| line == wanted), "missing: {wanted}");
        }
        // In the rawhide template nothing is a release, and the other way round.
        for line in text.lines() {
            assert_eq!(
                line.starts_with("fedora-rawhide.tpl "),
                line.contains("/development/rawhide/"),
                "{line}"
            );
        }
    }
}
