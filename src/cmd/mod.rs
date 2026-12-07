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
/// `--user` says, if anything) is only looked at for the others. A name
/// that is the user, or begins with it, is a full one short of its
/// `devclown-`: nobody means `devclown-alice-alice`.
pub fn box_name(user: Option<&str>, given: Option<&str>) -> Result<String> {
    let prefix = format!("{PREFIX}-");
    let name = match given {
        Some(name) if name.starts_with(&prefix) => name.to_string(),
        Some(name) => {
            let user = user_name(user)?;
            let begins_with_user = name
                .strip_prefix(user.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'));
            match begins_with_user {
                true => format!("{prefix}{name}"),
                false => format!("{prefix}{user}-{name}"),
            }
        }
        None => format!("{prefix}{}", user_name(user)?),
    };
    checked(name)
}

/// A full name, if it will do for a box.
fn checked(name: String) -> Result<String> {
    validate_name(&name)?;
    if let Some(why) = unusable(owner(&name)) {
        bail!(
            "{name:?} is not a usable name for a box: its user, {:?}, {why}",
            owner(&name)
        );
    }
    Ok(name)
}

/// What the name given to a command that looks for a box may stand for,
/// likeliest first: what [`box_name`] makes of it, then the full name short
/// of its `devclown-`, which reaches somebody else's box without spelling
/// all of it out. Given no name, the one reading is the box without one.
fn readings(user: Option<&str>, given: Option<&str>) -> Result<Vec<String>> {
    let prefix = format!("{PREFIX}-");
    let first = box_name(user, given);
    let second = given
        .filter(|name| !name.starts_with(&prefix))
        .and_then(|name| checked(format!("{prefix}{name}")).ok())
        .filter(|name| first.as_ref().ok() != Some(name));
    match (first, second) {
        (Ok(first), Some(second)) => Ok(vec![first, second]),
        (Ok(only), None) | (Err(_), Some(only)) => Ok(vec![only]),
        (Err(err), None) => Err(err),
    }
}

/// Which reading of a name is meant: the first that there is a box of. With
/// no such box the first one stands, for the caller to say so, or to clean
/// up after.
fn existing(readings: &[String], boxes: &[&str]) -> String {
    readings
        .iter()
        .find(|name| boxes.contains(&name.as_str()))
        .unwrap_or(&readings[0])
        .clone()
}

/// The box meant when none is named: the only one its user has, whatever it
/// is called, and otherwise `nameless`, the one that `devclown new` creates
/// when it is not given a name either. Several boxes and none of them that
/// one leaves nothing to go by.
fn default_box(nameless: &str, boxes: &[&str]) -> Result<String> {
    let user = owner(nameless);
    let mut mine: Vec<&str> = boxes
        .iter()
        .copied()
        .filter(|name| owner(name) == user)
        .collect();
    mine.sort_unstable();
    match mine[..] {
        [only] => Ok(only.to_string()),
        _ if mine.is_empty() || mine.contains(&nameless) => Ok(nameless.to_string()),
        _ => bail!(
            "{user} has several dev boxes, say which: {}",
            mine.join(", ")
        ),
    }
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

/// The full name of the box a command is about, and the box itself if there
/// is one. `given` is the name the command got, if any, in whichever form;
/// what exists decides between its readings, and stands in for it when
/// there is none.
pub fn look_up(
    vpc: &Vpc,
    user: Option<&str>,
    given: Option<&str>,
) -> Result<(String, Option<Instance>)> {
    // First, so that a name that cannot be right fails before anything is
    // asked of the API.
    let readings = readings(user, given)?;
    let instances = vpc.instances()?;
    let boxes: Vec<&str> = instances
        .iter()
        .filter(|i| i.vpc.name == PREFIX)
        .map(|i| i.name.as_str())
        .collect();
    let name = match given {
        Some(_) => existing(&readings, &boxes),
        None => default_box(&readings[0], &boxes)?,
    };
    let instance = instances.into_iter().find(|i| i.name == name);
    if let Some(instance) = &instance {
        ensure_ours(instance)?;
    }
    Ok((name, instance))
}

/// The box a command is about, which has to exist.
pub fn find_box(vpc: &Vpc, user: Option<&str>, given: Option<&str>) -> Result<Instance> {
    match look_up(vpc, user, given)? {
        (_, Some(instance)) => Ok(instance),
        (name, None) => bail!("there is no dev box named {name}"),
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
    fn takes_names_that_begin_with_the_user_as_full_ones() {
        for (given, name) in [
            ("alice", "devclown-alice"),
            ("alice-build", "devclown-alice-build"),
            // Only the user as a whole counts.
            ("alicia", "devclown-alice-alicia"),
            ("alice2-build", "devclown-alice-alice2-build"),
            // Somebody else's name is just a name: this is what `new` goes
            // by, and it creates boxes for nobody but its user.
            ("bob", "devclown-alice-bob"),
            ("bob-build", "devclown-alice-bob-build"),
        ] {
            assert_eq!(box_name(Some("alice"), Some(given)).unwrap(), name);
        }
        assert!(box_name(Some("alice"), Some("alice-")).is_err());
    }

    /// The box that alice means by `given`, with `boxes` around.
    fn meant(given: Option<&str>, boxes: &[&str]) -> Result<String> {
        let readings = readings(Some("alice"), given)?;
        match given {
            Some(_) => Ok(existing(&readings, boxes)),
            None => default_box(&readings[0], boxes),
        }
    }

    #[test]
    fn defaults_to_the_only_box() {
        let others = ["devclown-bob", "devclown-bob-build"];
        for (mine, name) in [
            (&["devclown-alice"][..], "devclown-alice"),
            (&["devclown-alice-build"], "devclown-alice-build"),
            (
                &["devclown-alice-build", "devclown-alice"],
                "devclown-alice",
            ),
            // Nothing to default to: the name is for the caller to report.
            (&[], "devclown-alice"),
        ] {
            let boxes = [mine, &others[..]].concat();
            assert_eq!(meant(None, &boxes).unwrap(), name, "{mine:?}");
        }

        let boxes = ["devclown-alice-b", "devclown-bob", "devclown-alice-a"];
        let err = meant(None, &boxes).unwrap_err().to_string();
        assert_eq!(
            err,
            "alice has several dev boxes, say which: devclown-alice-a, devclown-alice-b"
        );
    }

    #[test]
    fn takes_names_short_of_their_devclown() {
        let boxes = [
            "devclown-alice",
            "devclown-alice-build",
            "devclown-bob",
            "devclown-bob-build",
            "devclown-bob-test",
        ];
        for (given, name) in [
            ("alice", "devclown-alice"),
            ("alice-build", "devclown-alice-build"),
            ("bob", "devclown-bob"),
            ("bob-test", "devclown-bob-test"),
            // One's own box of that name comes first.
            ("build", "devclown-alice-build"),
            ("devclown-bob-build", "devclown-bob-build"),
            // Neither reading exists: the user's own stands.
            ("test", "devclown-alice-test"),
            ("carol", "devclown-alice-carol"),
        ] {
            assert_eq!(meant(Some(given), &boxes).unwrap(), name, "{given}");
        }

        let boxes = ["devclown-alice-bob", "devclown-bob"];
        assert_eq!(meant(Some("bob"), &boxes).unwrap(), "devclown-alice-bob");
        assert_eq!(meant(Some("devclown-bob"), &boxes).unwrap(), "devclown-bob");
    }

    #[test]
    fn reads_names_one_way_or_two() {
        let read = |given| readings(Some("alice"), given).unwrap();
        assert_eq!(read(None), ["devclown-alice"]);
        assert_eq!(read(Some("alice")), ["devclown-alice"]);
        assert_eq!(read(Some("devclown-bob")), ["devclown-bob"]);
        assert_eq!(
            read(Some("bob-build")),
            ["devclown-alice-bob-build", "devclown-bob-build"]
        );
        // `devclown-9lives` and `devclown-root-x` are nobody's boxes.
        assert_eq!(read(Some("9lives")), ["devclown-alice-9lives"]);
        assert_eq!(read(Some("root-x")), ["devclown-alice-root-x"]);
        // Too long with the user in it, short enough without.
        let long = format!("bob-{}", "a".repeat(40));
        assert_eq!(read(Some(&long)), [format!("devclown-{long}")]);
        // A name that will not do either way fails as it always did.
        assert!(readings(Some("alice"), Some("Build")).is_err());
        assert!(readings(Some("root"), None).is_err());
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
