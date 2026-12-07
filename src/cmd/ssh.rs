// SPDX-License-Identifier: MIT

//! `devclown ssh`: log in to a dev box.

use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use clap::Args;

use super::{address_of, find_box, owner};
use crate::api::Api;
use crate::paths;
use crate::vpc::Vpc;

#[derive(Args)]
pub struct SshArgs {
    /// Name of the box; the leading devclown- or devclown-USER- can be left out
    /// [default: your only box, else devclown-USER]
    name: Option<String>,

    /// A command to run on the box instead of a shell, or more options for ssh
    #[arg(last = true, value_name = "ARGS")]
    args: Vec<OsString>,
}

pub fn run(args: SshArgs, user: Option<&str>) -> Result<()> {
    let api = Api::new()?;
    let vpc = Vpc::new(&api);
    let instance = find_box(&vpc, user, args.name.as_deref())?;
    let name = &instance.name;
    if instance.status != "running" {
        bail!(
            "{name} is {}, not running; bring it up with: devclown start {name}",
            instance.status
        );
    }
    let Some(address) = address_of(&vpc, &instance)? else {
        bail!("{name} has no floating IP; `devclown new {name}` attaches one");
    };

    let destination = format!("{}@{address}", owner(name));
    // ssh takes over from here: the terminal and the exit status are its own.
    let failure = Command::new("ssh")
        .args(ssh_args(
            &known_hosts()?,
            &instance.id,
            &destination,
            &args.args,
        ))
        .exec();
    Err(failure).context("could not run ssh")
}

/// Where the host keys of boxes are remembered. Boxes come and go, each
/// with new host keys, and their addresses get handed out again, which
/// would soon have `~/.ssh/known_hosts` contradict itself; so devclown keeps
/// a file of its own.
fn known_hosts() -> Result<PathBuf> {
    let dir = paths::user_dir("XDG_STATE_HOME", ".local/state")?;
    paths::create_private(&dir)?;
    Ok(dir.join("known_hosts"))
}

/// The arguments for ssh. A box's host key is filed under its instance ID
/// rather than its address: the ID is the one thing that says "the same
/// machine as last time". It is taken on trust at first contact; the address
/// has only just come from the API, and nothing is at hand to check a
/// fingerprint against.
fn ssh_args(
    known_hosts: &Path,
    instance_id: &str,
    destination: &str,
    extra: &[OsString],
) -> Vec<OsString> {
    let mut file = OsString::from("UserKnownHostsFile=\"");
    file.push(known_hosts);
    file.push("\"");

    let mut args: Vec<OsString> = vec![
        "-o".into(),
        file,
        "-o".into(),
        format!("HostKeyAlias={instance_id}").into(),
        "-o".into(),
        "StrictHostKeyChecking=accept-new".into(),
        destination.into(),
    ];
    // After the destination ssh still takes options, and then the command.
    args.extend(extra.iter().cloned());
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_ssh_arguments() {
        let extra = ["-A".into(), "uname".into(), "-r".into()];
        let args = ssh_args(
            Path::new("/home/alice/.local/state/devclown/known_hosts"),
            "0717_0123abcd",
            "alice@203.0.113.7",
            &extra,
        );
        let args: Vec<&str> = args.iter().map(|arg| arg.to_str().unwrap()).collect();
        assert_eq!(
            args,
            [
                "-o",
                "UserKnownHostsFile=\"/home/alice/.local/state/devclown/known_hosts\"",
                "-o",
                "HostKeyAlias=0717_0123abcd",
                "-o",
                "StrictHostKeyChecking=accept-new",
                "alice@203.0.113.7",
                "-A",
                "uname",
                "-r",
            ]
        );
    }
}
