// SPDX-License-Identifier: MIT

//! `devclown start` and `devclown stop`.

use anyhow::Result;

use super::new::ssh_line;
use super::{box_name, find_box, name_scratch_disks, owner, wait_status};
use crate::api::Api;
use crate::vpc::Vpc;

pub fn start(user: Option<&str>, name: &str) -> Result<()> {
    let name = &box_name(user, Some(name))?;
    let api = Api::new()?;
    let vpc = Vpc::new(&api);
    let instance = find_box(&vpc, name)?;

    // An instance that is already starting or running needs no action, and
    // asking for one anyway is an error as far as the API is concerned. So
    // is asking one that has not finished stopping.
    if instance.status == "stopping" {
        wait_status(&vpc, &instance.id, "stopped")?;
    }
    if !matches!(instance.status.as_str(), "running" | "starting" | "restarting" | "pending") {
        vpc.instance_action(&instance.id, "start")?;
    }
    let instance = wait_status(&vpc, &instance.id, "running")?;
    name_scratch_disks(&vpc, &instance)?;
    println!("{name} is running: {}", ssh_line(&vpc, &instance)?);
    Ok(())
}

pub fn stop(user: Option<&str>, name: &str) -> Result<()> {
    let name = &box_name(user, Some(name))?;
    let api = Api::new()?;
    let vpc = Vpc::new(&api);
    let instance = find_box(&vpc, name)?;

    if instance.status == "stopped" {
        println!("{name} is already stopped");
        return Ok(());
    }
    if instance.status != "stopping" {
        vpc.instance_action(&instance.id, "stop")?;
    }
    wait_status(&vpc, &instance.id, "stopped")?;
    println!("{name} is stopped");
    println!(
        "IBM Cloud discards instance storage on stop: /var/cache, ~/.cache and /var/lib/mock \
         start out empty next time. /home/{} is on the data volume and stays.",
        owner(name)
    );
    Ok(())
}
