// SPDX-License-Identifier: MIT

//! The commands, and what they share.

use std::env;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};

use crate::PREFIX;
use crate::api::wait_for;
use crate::vpc::{Instance, Vpc, reasons};

pub mod config;
pub mod destroy;
pub mod list;
pub mod new;
pub mod power;
pub mod ssh;

/// Accounts and groups a Fedora Cloud image comes with, and `mock`, which the
/// packages bring: an account of the same name cannot be created on the box.
const TAKEN: &[&str] = &[
    "root",
    "bin",
    "daemon",
    "adm",
    "lp",
    "sync",
    "shutdown",
    "halt",
    "mail",
    "operator",
    "games",
    "ftp",
    "nobody",
    "dbus",
    "tss",
    "unbound",
    "sssd",
    "dhcpcd",
    "sshd",
    "chrony",
    "sys",
    "tty",
    "disk",
    "mem",
    "kmem",
    "wheel",
    "cdrom",
    "man",
    "dialout",
    "floppy",
    "utmp",
    "tape",
    "kvm",
    "video",
    "lock",
    "audio",
    "users",
    "clock",
    "input",
    "render",
    "sgx",
    "empower",
    "printadmin",
    "mock",
];

/// Who a box is for: the user given (by `--user`, or else the settings on
/// file), else the login name of whoever runs devclown. An account is shared by several people, so the user goes
/// into the name of everything created for one of them, and is the account
/// they log in to on their boxes.
fn user_name(given: Option<&str>) -> Result<String> {
    let raw = match given {
        Some(user) => user.to_string(),
        None => ["USER", "LOGNAME"]
            .iter()
            .filter_map(|var| env::var(var).ok())
            .find(|login| !login.is_empty())
            .unwrap_or_default(),
    };
    let user = tidy_user(&raw);
    match (unusable(&user), given) {
        (None, _) => Ok(user),
        (Some(why), Some(_)) => bail!("user {raw:?} {why}"),
        (Some(why), None) => bail!("$USER, {raw:?}, {why}; pass --user"),
    }
}

/// A user name reduced to what can go into a resource name without being
/// mistaken for more than one part of it: lowercase letters and digits.
fn tidy_user(raw: &str) -> String {
    raw.to_ascii_lowercase()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect()
}

/// What is wrong with a user name, if anything: it has to do as a login.
fn unusable(user: &str) -> Option<&'static str> {
    if user.is_empty() {
        Some("has no letters or digits to make a user name of")
    } else if !user.starts_with(|c: char| c.is_ascii_lowercase()) {
        Some("does not start with a letter, as a login has to")
    } else if user.len() > 32 {
        Some("is longer than the 32 characters a login can have")
    } else if TAKEN.contains(&user) {
        Some("is a system account on the box and cannot be the login")
    } else {
        None
    }
}

/// The full name of a box. Boxes are named after whoever they are for:
/// `devclown-USER`, or `devclown-USER-NAME` when given a name. A name that
/// is already a full one, as `devclown list` prints them, is used as it is;
/// that is also how to reach somebody else's box, and why `user` (what
/// `--user` says, if anything) is only looked at for the other two.
pub fn box_name(user: Option<&str>, given: Option<&str>) -> Result<String> {
    let prefix = format!("{PREFIX}-");
    let name = match given {
        Some(name) if name.starts_with(&prefix) => name.to_string(),
        Some(name) => format!("{prefix}{}-{name}", user_name(user)?),
        None => format!("{prefix}{}", user_name(user)?),
    };
    validate_name(&name)?;
    if let Some(why) = unusable(owner(&name)) {
        bail!(
            "{name:?} is not a usable name for a box: its user, {:?}, {why}",
            owner(&name)
        );
    }
    Ok(name)
}

/// Whose box this is: the user in its name, which is also the account on it.
pub fn owner(box_name: &str) -> &str {
    box_name
        .strip_prefix(PREFIX)
        .and_then(|rest| rest.strip_prefix('-'))
        .and_then(|rest| rest.split('-').next())
        .unwrap_or_default()
}

/// IBM Cloud names are lowercase letters, digits and dashes, starting with a
/// letter, up to 63 characters; ours get suffixes as long as `-scratch-1`.
fn validate_name(name: &str) -> Result<()> {
    let ok = name.len() <= 53
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && !name.ends_with('-')
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !ok {
        bail!(
            "{name:?} is not a usable name for a box: use lowercase letters, digits and \
             dashes, at most 53 characters in all"
        );
    }
    Ok(())
}

/// Refuses to go near instances that devclown did not create.
pub fn ensure_ours(instance: &Instance) -> Result<()> {
    if instance.vpc.name != PREFIX {
        bail!(
            "instance {} is in VPC {}, not {PREFIX}: devclown did not create it and will not touch it",
            instance.name,
            instance.vpc.name
        );
    }
    Ok(())
}

pub fn find_box(vpc: &Vpc, name: &str) -> Result<Instance> {
    match vpc.instances()?.into_iter().find(|i| i.name == name) {
        Some(instance) => {
            ensure_ours(&instance)?;
            Ok(instance)
        }
        None => bail!("there is no dev box named {name}"),
    }
}

/// Waits for an instance to become `running` or `stopped`.
pub fn wait_status(vpc: &Vpc, id: &str, wanted: &str) -> Result<Instance> {
    let began = Instant::now();
    wait_for(
        &format!("waiting for the instance to be {wanted}"),
        Duration::from_secs(15 * 60),
        Duration::from_secs(5),
        || {
            let Some(instance) = vpc.instance(id)? else {
                bail!("the instance disappeared");
            };
            if instance.status == wanted {
                return Ok(Some(instance));
            }
            // An instance that cannot start (no capacity, say) ends up
            // failed, or back at stopped with the reason attached. Right
            // after a start request it may still show the previous stop and
            // whatever caused that, so stopped only counts after a while.
            let gave_up = instance.status == "stopped"
                && instance
                    .status_reasons
                    .iter()
                    .any(|r| r.code.starts_with("cannot_start"))
                && began.elapsed() > Duration::from_secs(30);
            let stuck = instance.status == "failed" || gave_up;
            if stuck {
                bail!(
                    "the instance is {}: {}",
                    instance.status,
                    reasons(&instance.status_reasons)
                );
            }
            Ok(None)
        },
    )
}

/// Names a box's instance storage disks after it. They cannot be named when
/// the instance is created, and are replaced by new ones (with new random
/// names) whenever it is stopped and started.
pub fn name_scratch_disks(vpc: &Vpc, instance: &Instance) -> Result<()> {
    let several = instance.disks.len() > 1;
    for (index, disk) in instance.disks.iter().enumerate() {
        let wanted = match several {
            true => format!("{}-scratch-{}", instance.name, index + 1),
            false => format!("{}-scratch", instance.name),
        };
        if disk.name != wanted {
            vpc.rename(
                &format!("instances/{}/disks/{}", instance.id, disk.id),
                &wanted,
            )?;
        }
    }
    Ok(())
}

/// The public address of a box, if it has a floating IP.
pub fn address_of(vpc: &Vpc, instance: &Instance) -> Result<Option<String>> {
    let Ok(vni) = instance.vni() else {
        return Ok(None);
    };
    Ok(vpc
        .floating_ips()?
        .into_iter()
        .find(|ip| ip.target.as_ref().is_some_and(|t| t.id == vni))
        .map(|ip| ip.address))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn takes_the_user_it_is_given() {
        assert_eq!(user_name(Some("alice")).unwrap(), "alice");
        assert_eq!(user_name(Some("Alice.Smith")).unwrap(), "alicesmith");
        assert_eq!(user_name(Some("svc-build_2")).unwrap(), "svcbuild2");
        assert!(user_name(Some(&"a".repeat(32))).is_ok());
        let too_long = "a".repeat(33);
        for bad in [
            "",
            "...",
            "---",
            "9lives",
            "root",
            "Wheel",
            "mock",
            too_long.as_str(),
        ] {
            assert!(user_name(Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn names_boxes_after_their_user() {
        assert_eq!(box_name(Some("alice"), None).unwrap(), "devclown-alice");
        assert_eq!(
            box_name(Some("alice"), Some("build")).unwrap(),
            "devclown-alice-build"
        );
        assert_eq!(
            box_name(Some("alice"), Some("9lives")).unwrap(),
            "devclown-alice-9lives"
        );

        for bad in ["", "Build", "a_b", "a.b", "x-"] {
            assert!(box_name(Some("alice"), Some(bad)).is_err(), "{bad}");
        }
        // 53 characters in all: 15 are "devclown-alice-".
        assert!(box_name(Some("alice"), Some(&"a".repeat(38))).is_ok());
        assert!(box_name(Some("alice"), Some(&"a".repeat(39))).is_err());
    }

    #[test]
    fn takes_full_names_as_they_are() {
        // Such as somebody else's box. Who is asking does not come into it,
        // so it need not be anybody usable.
        for asking in ["alice", "root", "..."] {
            assert_eq!(
                box_name(Some(asking), Some("devclown-bob-build")).unwrap(),
                "devclown-bob-build"
            );
        }
        assert_eq!(
            box_name(Some("alice"), Some("devclown-alice")).unwrap(),
            "devclown-alice"
        );

        // The user in a full name still has to do as a login.
        for bad in [
            "devclown-",
            "devclown--x",
            "devclown-Bob",
            "devclown-9lives",
            "devclown-root-x",
        ] {
            assert!(box_name(Some("alice"), Some(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn reads_the_user_off_a_box_name() {
        assert_eq!(owner("devclown-alice"), "alice");
        assert_eq!(owner("devclown-alice-build"), "alice");
        assert_eq!(owner("devclown-bob-build-2"), "bob");
        assert_eq!(owner("devclown-"), "");
        assert_eq!(owner("devclownalice"), "");
        assert_eq!(owner("build"), "");
    }

    #[test]
    fn validates_names() {
        for good in ["a", "devclown-alice", "f45-box2"] {
            assert!(validate_name(good).is_ok(), "{good}");
        }
        assert!(validate_name(&"a".repeat(53)).is_ok());
        let too_long = "a".repeat(54);
        for bad in [
            "",
            "Box",
            "9lives",
            "-x",
            "x-",
            "a_b",
            "a.b",
            too_long.as_str(),
        ] {
            assert!(validate_name(bad).is_err(), "{bad}");
        }
    }
}
