// SPDX-License-Identifier: MIT

//! `devclown destroy`: delete a dev box and what was created for it.
//!
//! The data volume holds the user's home and is kept unless asked otherwise.
//! This also cleans up after a box that is already gone, or was only half
//! created.

use std::io::{self, BufRead, Write};
use std::time::Duration;

use anyhow::{Result, bail};
use clap::Args;

use super::{box_name, ensure_ours, owner};
use crate::PREFIX;
use crate::api::{Api, retry_while_settling, wait_for};
use crate::vpc::Vpc;

#[derive(Args)]
pub struct DestroyArgs {
    /// Name of the box, with or without the leading devclown-USER-
    name: String,

    /// Also delete the data volume, and with it the home directory
    #[arg(long)]
    delete_data: bool,

    /// Do not ask for confirmation
    #[arg(long, short)]
    yes: bool,
}

pub fn run(args: DestroyArgs, user: Option<&str>) -> Result<()> {
    let name = box_name(user, Some(&args.name))?;
    let name = name.as_str();
    let api = Api::new()?;
    let vpc = Vpc::new(&api);

    let instance = vpc.instances()?.into_iter().find(|i| i.name == name);
    if let Some(instance) = &instance {
        ensure_ours(instance)?;
    }
    let vni = instance.as_ref().and_then(|i| i.vni().ok());
    let boot = instance.as_ref().and_then(|i| i.boot_volume());

    // Floating IPs attached to the box, or reserved under its name and
    // attached to nothing.
    let addresses: Vec<_> = vpc
        .floating_ips()?
        .into_iter()
        .filter(|ip| match &ip.target {
            Some(target) => Some(target.id.as_str()) == vni,
            None => ip.name == name,
        })
        .collect();
    let network = vpc.networks()?.into_iter().find(|n| n.name == PREFIX);
    let firewall = match &network {
        Some(network) => vpc
            .security_groups()?
            .into_iter()
            .find(|g| g.name == name && g.vpc.id == network.id),
        None => None,
    };
    let data_name = format!("{name}-data");
    let data = vpc.volumes()?.into_iter().find(|v| v.name == data_name);

    let doomed_data = data.as_ref().filter(|_| args.delete_data);
    if let Some(volume) = doomed_data
        && instance.is_none()
        && volume.attachment_state != "unattached"
    {
        bail!("volume {data_name} is attached to an instance that is not a dev box named {name}");
    }
    if instance.is_none() && addresses.is_empty() && firewall.is_none() && doomed_data.is_none() {
        match &data {
            Some(_) => bail!(
                "there is no dev box named {name}; its data volume {data_name} still exists (--delete-data removes it)"
            ),
            None => bail!("there is no dev box named {name}"),
        }
    }

    println!("This will delete:");
    if let Some(instance) = &instance {
        println!(
            "  instance        {} ({}), with its boot volume",
            instance.name, instance.status
        );
    }
    for ip in &addresses {
        println!("  floating ip     {} ({})", ip.name, ip.address);
    }
    if let Some(group) = &firewall {
        println!("  security group  {}", group.name);
    }
    match (&data, args.delete_data) {
        (Some(volume), true) => {
            println!(
                "  data volume     {} ({}G), INCLUDING /home/{}",
                volume.name,
                volume.capacity,
                owner(name)
            )
        }
        (Some(volume), false) => println!(
            "and keep data volume {} ({}G), which `devclown new {name}` will attach again.",
            volume.name, volume.capacity
        ),
        (None, _) => {}
    }
    if !args.yes && !confirm()? {
        bail!("nothing was deleted");
    }

    if let Some(instance) = &instance {
        vpc.delete_instance(&instance.id)?;
        wait_for(
            "waiting for the instance to be deleted",
            Duration::from_secs(10 * 60),
            Duration::from_secs(5),
            || Ok(vpc.instance(&instance.id)?.is_none().then_some(())),
        )?;
        println!("deleted instance {name}");
    }
    for ip in &addresses {
        retry_while_settling(|| vpc.delete_floating_ip(&ip.id))?;
        println!("released floating IP {}", ip.address);
    }
    if vni.is_some() || boot.is_some() {
        // IBM Cloud deletes these along with the instance, but a little
        // after it, and until then their names are taken: a `devclown new`
        // of the same box would trip over them.
        wait_for(
            "waiting for the network interface and boot volume to be deleted",
            Duration::from_secs(5 * 60),
            Duration::from_secs(3),
            || {
                let interface = match vni {
                    Some(id) => vpc.virtual_network_interface(id)?.is_some(),
                    None => false,
                };
                let volume = match boot {
                    Some(id) => vpc.volume(id)?.is_some(),
                    None => false,
                };
                Ok((!interface && !volume).then_some(()))
            },
        )?;
    }
    if let Some(group) = &firewall {
        // The group stays in use until the box's network interface is gone.
        retry_while_settling(|| vpc.delete_security_group(&group.id))?;
        println!("deleted security group {}", group.name);
    }
    if let Some(volume) = doomed_data {
        wait_for(
            "waiting for the data volume to detach",
            Duration::from_secs(5 * 60),
            Duration::from_secs(5),
            || {
                let detached = vpc
                    .volume(&volume.id)?
                    .is_none_or(|v| v.attachment_state == "unattached");
                Ok(detached.then_some(()))
            },
        )?;
        retry_while_settling(|| vpc.delete_volume(&volume.id))?;
        // A deleted volume stays around for a moment, name and all.
        wait_for(
            "waiting for the data volume to be deleted",
            Duration::from_secs(5 * 60),
            Duration::from_secs(3),
            || Ok(vpc.volume(&volume.id)?.is_none().then_some(())),
        )?;
        println!("deleted data volume {data_name}");
    }
    Ok(())
}

fn confirm() -> Result<bool> {
    print!("Proceed? [y/N] ");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().lock().read_line(&mut answer)?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes"))
}
