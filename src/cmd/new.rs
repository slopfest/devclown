// SPDX-License-Identifier: MIT

//! `devclown new`: create a dev box and everything it needs.
//!
//! Every step looks for the resource by name before creating it, so a run
//! that was interrupted can simply be repeated.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use clap::Args;
use serde_json::{Value, json};

use super::{address_of, box_name, ensure_ours, name_scratch_disks, owner, wait_status};
use crate::api::{Api, need, retry_while_settling, wait_for};
use crate::arch::Arch;
use crate::image;
use crate::platform;
use crate::sshkey::{self, PublicKey};
use crate::userdata::{self, Guest};
use crate::vpc::{
    FloatingIp, Instance, Key, Named, Network, Profile, REGION, SecurityGroup, Subnet, Volume, Vpc,
};
use crate::{PREFIX, report};

const ARCH: Arch = Arch::X86_64;
const BOOT_PROFILE: &str = "general-purpose";
const DATA_PROFILE: &str = "10iops-tier";

#[derive(Args)]
pub struct NewArgs {
    /// Name of the box: NAME makes devclown-USER-NAME [default: devclown-USER]
    name: Option<String>,

    /// Fedora Cloud release to install [default: the current stable release]
    #[arg(long, value_name = "N")]
    release: Option<u32>,

    /// Instance profile
    #[arg(long, default_value = ARCH.default_profile())]
    profile: String,

    /// Boot volume size in GB
    #[arg(long, value_name = "GB", default_value_t = 100, value_parser = clap::value_parser!(u64).range(10..=250))]
    boot_size: u64,

    /// Data volume size in GB; the volume holds the home directory and outlives the box
    #[arg(long, value_name = "GB", default_value_t = 500, value_parser = clap::value_parser!(u64).range(10..=4800))]
    data_size: u64,

    /// SSH public key to install [default: ~/.ssh/id_ed25519.pub, else ~/.ssh/id_rsa.pub]
    #[arg(long, value_name = "PATH")]
    ssh_key: Option<PathBuf>,

    /// Address or CIDR block that may reach SSH; can be given more than once
    #[arg(long, value_name = "ADDR|CIDR", default_value = "0.0.0.0/0")]
    allow_ssh_from: Vec<String>,

    /// Only look: report what exists and what would be created
    #[arg(long)]
    dry_run: bool,
}

/// What was asked for, settled before anything is looked up.
struct Request<'a> {
    user: &'a str,
    name: &'a str,
    sources: &'a [Value],
    key: &'a PublicKey,
}

pub fn run(args: NewArgs, user: Option<&str>) -> Result<()> {
    let name = box_name(user, args.name.as_deref())?;
    let user = owner(&name);
    let sources = args
        .allow_ssh_from
        .iter()
        .map(|source| ssh_source(source))
        .collect::<Result<Vec<_>>>()?;
    let key = sshkey::load(args.ssh_key.as_deref())?;

    let api = Api::new()?;
    let vpc = Vpc::new(&api);
    let group = platform::resource_group(&api, args.dry_run)?;

    let existing = vpc.instances()?.into_iter().find(|i| i.name == name);
    let created = existing.is_none();
    let instance = match existing {
        Some(instance) => {
            ensure_ours(&instance)?;
            report("instance", &name, &format!("exists, {}", instance.status));
            instance
        }
        None => {
            let request = Request {
                user,
                name: &name,
                sources: &sources,
                key: &key,
            };
            match create(&api, &vpc, &args, &request, group.as_ref())? {
                Some(instance) => instance,
                None => return Ok(()), // dry run
            }
        }
    };

    let Some(address) = ensure_floating_ip(&vpc, &instance, &name, group.as_ref(), args.dry_run)?
    else {
        return Ok(()); // dry run
    };
    if args.dry_run {
        return Ok(());
    }
    if !created && matches!(instance.status.as_str(), "stopped" | "stopping") {
        println!("{name} is stopped; bring it up with: devclown start {name}");
        return Ok(());
    }

    let instance = wait_status(&vpc, &instance.id, "running")?;
    name_scratch_disks(&vpc, &instance)?;
    let reachable = wait_ssh(&address.address);
    println!("{name} is up: ssh {user}@{}", address.address);
    if !reachable {
        println!(
            "(sshd did not answer from here yet; check --allow-ssh-from if it stays that way)"
        );
    }
    if created {
        println!();
        println!("First boot is still setting the box up (storage, dnf upgrade, packages) and");
        println!("reboots it once when done. To follow along:");
        println!(
            "  ssh {user}@{} sudo tail -f /var/log/cloud-init-output.log",
            address.address
        );
    }
    Ok(())
}

/// Creates the instance and whatever it depends on. `None` in a dry run.
fn create(
    api: &Api,
    vpc: &Vpc,
    args: &NewArgs,
    request: &Request,
    group: Option<&Named>,
) -> Result<Option<Instance>> {
    let dry_run = args.dry_run;
    let name = request.name;

    let profile = vpc.profile(&args.profile)?.ok_or_else(|| {
        anyhow!(
            "instance profile {} is not offered in {REGION}",
            args.profile
        )
    })?;
    if profile.arch() != Some(ARCH.ibm()) {
        bail!("instance profile {} is not {}", profile.name, ARCH.fedora());
    }
    let scratch = profile.instance_disks()?;

    // A data volume left behind by an earlier box of this name is picked up
    // again, and decides where the box has to live.
    let data_name = format!("{name}-data");
    let data = vpc.volumes()?.into_iter().find(|v| v.name == data_name);
    if let Some(volume) = &data
        && volume.attachment_state != "unattached"
    {
        bail!("volume {data_name} already exists and is attached to another instance");
    }
    let zone = pick_zone(&profile, data.as_ref())?;
    report("zone", &zone, &format!("for {}", profile.name));

    let key = ensure_key(vpc, request.user, request.key, group, dry_run)?;
    let network = ensure_network(vpc, group, dry_run)?;
    let subnet = ensure_subnet(vpc, network.as_ref(), &zone, group, dry_run)?;
    let firewall =
        ensure_security_group(vpc, network.as_ref(), name, request.sources, group, dry_run)?;
    let image = image::ensure(api, vpc, group, ARCH, args.release, dry_run)?;

    let (data_gb, data_volume) = match &data {
        Some(volume) => {
            report(
                "data volume",
                &data_name,
                &format!("exists, {}G, will be attached", volume.capacity),
            );
            (volume.capacity, json!({"id": volume.id}))
        }
        None => {
            let plan = if dry_run {
                "would create"
            } else {
                "will be created"
            };
            report(
                "data volume",
                &data_name,
                &format!("{plan}, {}G {DATA_PROFILE}", args.data_size),
            );
            let volume = json!({
                "name": data_name,
                "capacity": args.data_size,
                "profile": {"name": DATA_PROFILE},
            });
            (args.data_size, volume)
        }
    };

    if dry_run {
        report("instance", name, "would create");
        report("floating ip", name, "would create");
        return Ok(None);
    }

    let group = need(group, "resource group")?;
    let user_data = userdata::render(&Guest {
        user: request.user,
        data_gb,
        scratch_disks: scratch.len(),
    });
    let prototype = json!({
        "name": name,
        "zone": {"name": zone},
        "profile": {"name": profile.name},
        "vpc": {"id": need(network.as_ref(), "VPC")?.id},
        "image": {"id": need(image.as_ref(), "image")?.id},
        "keys": [{"id": need(key.as_ref(), "SSH key")?.id}],
        "resource_group": {"id": group.id},
        "user_data": user_data,
        // Everything is given a name here; what is not gets a random one.
        "boot_volume_attachment": {
            "name": format!("{name}-boot"),
            "delete_volume_on_instance_delete": true,
            "volume": {
                "name": format!("{name}-boot"),
                // Always spelled out: left alone, a custom image's boot
                // volume is only as large as the image.
                "capacity": args.boot_size,
                "profile": {"name": BOOT_PROFILE},
            },
        },
        "volume_attachments": [{
            "name": data_name,
            "delete_volume_on_instance_delete": false,
            "volume": data_volume,
        }],
        "primary_network_attachment": {
            "name": "eth0",
            "virtual_network_interface": {
                "name": name,
                "primary_ip": {"name": name, "auto_delete": true},
                "subnet": {"id": need(subnet.as_ref(), "subnet")?.id},
                "security_groups": [{"id": need(firewall.as_ref(), "security group")?.id}],
                "auto_delete": true,
            },
        },
    });
    let instance = vpc
        .create_instance(&prototype)
        .with_context(|| format!("creating instance {name}"))?;
    report("instance", name, "created");
    Ok(Some(instance))
}

/// Turns an `--allow-ssh-from` value into the `remote` of a security group rule.
fn ssh_source(source: &str) -> Result<Value> {
    let invalid = || anyhow!("{source:?} is not an IPv4 address or CIDR block");
    match source.split_once('/') {
        Some((address, length)) => {
            address.parse::<Ipv4Addr>().map_err(|_| invalid())?;
            if !length.parse::<u8>().is_ok_and(|bits| bits <= 32) {
                return Err(invalid());
            }
            Ok(json!({"cidr_block": source}))
        }
        None => {
            source.parse::<Ipv4Addr>().map_err(|_| invalid())?;
            Ok(json!({"address": source}))
        }
    }
}

/// The zone of the data volume when one is being re-attached, otherwise
/// the first zone that offers the profile.
fn pick_zone(profile: &Profile, data: Option<&Volume>) -> Result<String> {
    let offered: Vec<&str> = profile.zones.iter().map(|z| z.name.as_str()).collect();
    match data {
        Some(volume) => {
            let zone = volume.zone.name.as_str();
            if !offered.is_empty() && !offered.contains(&zone) {
                bail!(
                    "volume {} is in {zone}, where profile {} is not offered",
                    volume.name,
                    profile.name
                );
            }
            Ok(zone.to_string())
        }
        None => Ok(offered
            .first()
            .map(|zone| zone.to_string())
            .unwrap_or_else(|| format!("{REGION}-1"))),
    }
}

/// Keys are personal, so a key's name says whose it is.
fn key_name(user: &str, key: &PublicKey) -> String {
    format!("{PREFIX}-{user}-{}", key.short)
}

/// IBM Cloud refuses to store the same public key twice in a region, so a
/// key that is already there under any name is used as is.
fn ensure_key(
    vpc: &Vpc,
    user: &str,
    key: &PublicKey,
    group: Option<&Named>,
    dry_run: bool,
) -> Result<Option<Key>> {
    if let Some(existing) = vpc
        .keys()?
        .into_iter()
        .find(|k| k.fingerprint == key.fingerprint)
    {
        report("ssh key", &existing.name, "exists");
        return Ok(Some(existing));
    }
    let name = key_name(user, key);
    if dry_run {
        report("ssh key", &name, "would create");
        return Ok(None);
    }
    let group = need(group, "resource group")?;
    let created = vpc.create_key(&name, &key.openssh, key.kind, &group.id)?;
    report("ssh key", &name, "created");
    Ok(Some(created))
}

fn ensure_network(vpc: &Vpc, group: Option<&Named>, dry_run: bool) -> Result<Option<Network>> {
    if let Some(existing) = vpc.networks()?.into_iter().find(|n| n.name == PREFIX) {
        report("vpc", PREFIX, "exists");
        name_network_parts(vpc, &existing, dry_run)?;
        return Ok(Some(existing));
    }
    if dry_run {
        report("vpc", PREFIX, "would create");
        return Ok(None);
    }
    let group = need(group, "resource group")?;
    let created = vpc.create_network(PREFIX, &group.id)?;
    let ready = wait_for(
        "waiting for the VPC",
        Duration::from_secs(5 * 60),
        Duration::from_secs(3),
        || {
            let network = vpc.network(&created.id)?;
            Ok((network.status == "available").then_some(network))
        },
    )?;
    report("vpc", PREFIX, "created");
    name_network_parts(vpc, &ready, false)?;
    Ok(Some(ready))
}

/// A VPC is born with an ACL, a security group, a routing table and an
/// address prefix per zone, which IBM Cloud names at random
/// ("chump-speckled-barn-expensive"). Name them after the VPC instead, so
/// that it is plain what they belong to.
fn name_network_parts(vpc: &Vpc, network: &Network, dry_run: bool) -> Result<()> {
    let tidy = |kind: &str, path: String, current: &str, wanted: String| -> Result<()> {
        if current == wanted {
            return Ok(());
        }
        if dry_run {
            report(kind, &wanted, &format!("would be renamed from {current}"));
        } else {
            vpc.rename(&path, &wanted)?;
            report(kind, &wanted, &format!("renamed from {current}"));
        }
        Ok(())
    };

    let id = &network.id;
    if let Some(acl) = &network.default_network_acl {
        let path = format!("network_acls/{}", acl.id);
        tidy(
            "network acl",
            path,
            &acl.name,
            format!("{PREFIX}-default-acl"),
        )?;
    }
    if let Some(group) = &network.default_security_group {
        let path = format!("security_groups/{}", group.id);
        tidy(
            "security group",
            path,
            &group.name,
            format!("{PREFIX}-default-sg"),
        )?;
    }
    if let Some(table) = &network.default_routing_table {
        let path = format!("vpcs/{id}/routing_tables/{}", table.id);
        tidy(
            "routing table",
            path,
            &table.name,
            format!("{PREFIX}-default-routes"),
        )?;
    }
    for prefix in vpc.address_prefixes(id)? {
        if prefix.is_default {
            let path = format!("vpcs/{id}/address_prefixes/{}", prefix.id);
            let wanted = format!("{PREFIX}-{}", prefix.zone.name);
            tidy("address prefix", path, &prefix.name, wanted)?;
        }
    }
    Ok(())
}

fn ensure_subnet(
    vpc: &Vpc,
    network: Option<&Network>,
    zone: &str,
    group: Option<&Named>,
    dry_run: bool,
) -> Result<Option<Subnet>> {
    let name = format!("{PREFIX}-{zone}");
    if let Some(network) = network
        && let Some(existing) = vpc
            .subnets()?
            .into_iter()
            .find(|s| s.name == name && s.vpc.id == network.id)
    {
        report("subnet", &name, "exists");
        return Ok(Some(existing));
    }
    if dry_run {
        report("subnet", &name, "would create");
        return Ok(None);
    }
    let network = need(network, "VPC")?;
    let group = need(group, "resource group")?;
    let created = vpc.create_subnet(&name, &network.id, zone, &group.id)?;
    let ready = wait_for(
        "waiting for the subnet",
        Duration::from_secs(5 * 60),
        Duration::from_secs(3),
        || {
            let subnet = vpc.subnet(&created.id)?;
            Ok((subnet.status == "available").then_some(subnet))
        },
    )?;
    report("subnet", &name, "created");
    Ok(Some(ready))
}

/// Each box gets its own security group, so that `--allow-ssh-from` applies
/// to that box alone. One that already exists is left as it is.
fn ensure_security_group(
    vpc: &Vpc,
    network: Option<&Network>,
    name: &str,
    sources: &[Value],
    group: Option<&Named>,
    dry_run: bool,
) -> Result<Option<SecurityGroup>> {
    if let Some(network) = network
        && let Some(existing) = vpc
            .security_groups()?
            .into_iter()
            .find(|g| g.name == name && g.vpc.id == network.id)
    {
        report("security group", name, "exists, left as it is");
        return Ok(Some(existing));
    }
    let allowed = sources
        .iter()
        .filter_map(|s| s["cidr_block"].as_str().or(s["address"].as_str()))
        .collect::<Vec<_>>()
        .join(", ");
    if dry_run {
        report(
            "security group",
            name,
            &format!("would create, ssh from {allowed}"),
        );
        return Ok(None);
    }
    let network = need(network, "VPC")?;
    let group = need(group, "resource group")?;
    let anywhere = json!({"cidr_block": "0.0.0.0/0"});
    let mut rules = vec![
        json!({"direction": "outbound", "protocol": "icmp_tcp_udp", "remote": anywhere}),
        json!({"direction": "inbound", "protocol": "icmp", "remote": anywhere}),
    ];
    for source in sources {
        rules.push(json!({
            "direction": "inbound",
            "protocol": "tcp",
            "port_min": 22,
            "port_max": 22,
            "remote": source,
        }));
    }
    let created = vpc.create_security_group(name, &network.id, &group.id, rules)?;
    report(
        "security group",
        name,
        &format!("created, ssh from {allowed}"),
    );
    Ok(Some(created))
}

/// Gives the box its public address. Done right after the instance is
/// created rather than once it runs: the floating IP is also the box's way
/// out, and first boot wants the network. `None` in a dry run that would
/// have had to change something.
fn ensure_floating_ip(
    vpc: &Vpc,
    instance: &Instance,
    name: &str,
    group: Option<&Named>,
    dry_run: bool,
) -> Result<Option<FloatingIp>> {
    let vni = instance.vni()?;
    let addresses = vpc.floating_ips()?;
    let attached = |ip: &FloatingIp| ip.target.as_ref().is_some_and(|t| t.id == vni);
    if let Some(existing) = addresses.iter().find(|ip| attached(ip)) {
        report(
            "floating ip",
            &existing.name,
            &format!("exists, {}", existing.address),
        );
        return Ok(Some(existing.clone()));
    }

    // One reserved under this name but not attached to anything is taken over.
    let spare = addresses.into_iter().find(|ip| ip.name == name);
    if spare.as_ref().is_some_and(|ip| ip.target.is_some()) {
        bail!("floating IP {name} already exists and is attached to something else");
    }
    if dry_run {
        let plan = if spare.is_some() {
            "would attach"
        } else {
            "would create"
        };
        report("floating ip", name, plan);
        return Ok(None);
    }
    let group = need(group, "resource group")?;
    let address = retry_while_settling(|| match &spare {
        Some(ip) => vpc.bind_floating_ip(&ip.id, vni),
        None => vpc.create_floating_ip(name, &group.id, vni),
    })
    .with_context(|| format!("attaching a floating IP to {name}"))?;
    report(
        "floating ip",
        name,
        &format!("attached, {}", address.address),
    );
    Ok(Some(address))
}

/// Waits a few minutes for sshd to accept connections. Not being able to
/// reach it is not an error: this machine may not be among the allowed sources.
fn wait_ssh(address: &str) -> bool {
    let Ok(ip) = address.parse::<IpAddr>() else {
        return false;
    };
    let socket = SocketAddr::new(ip, 22);
    wait_for(
        "waiting for sshd",
        Duration::from_secs(5 * 60),
        Duration::from_secs(3),
        || Ok(TcpStream::connect_timeout(&socket, Duration::from_secs(3)).ok()),
    )
    .is_ok()
}

/// Looks up a box's address for commands that only need to print it.
pub fn ssh_line(vpc: &Vpc, instance: &Instance) -> Result<String> {
    Ok(match address_of(vpc, instance)? {
        Some(address) => format!("ssh {}@{address}", owner(&instance.name)),
        None => "it has no floating IP; `devclown new` with the same name attaches one".to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_keys_after_their_user() {
        let key = PublicKey {
            openssh: String::new(),
            kind: "ed25519",
            fingerprint: String::new(),
            short: "0123abcd".to_string(),
        };
        assert_eq!(key_name("alice", &key), "devclown-alice-0123abcd");
    }

    #[test]
    fn parses_ssh_sources() {
        assert_eq!(
            ssh_source("0.0.0.0/0").unwrap(),
            json!({"cidr_block": "0.0.0.0/0"})
        );
        assert_eq!(
            ssh_source("203.0.113.0/24").unwrap(),
            json!({"cidr_block": "203.0.113.0/24"})
        );
        assert_eq!(
            ssh_source("203.0.113.7").unwrap(),
            json!({"address": "203.0.113.7"})
        );
        for bad in [
            "",
            "example.com",
            "203.0.113.7/33",
            "203.0.113/24",
            "::1",
            "1.2.3.4/",
        ] {
            assert!(ssh_source(bad).is_err(), "{bad}");
        }
    }

    fn profile(zones: &[&str]) -> Profile {
        serde_json::from_value(json!({
            "name": "hx4da-16x64",
            "zones": zones.iter().map(|z| json!({"name": z})).collect::<Vec<_>>(),
        }))
        .unwrap()
    }

    fn volume(zone: &str) -> Volume {
        serde_json::from_value(json!({
            "id": "r006-v", "name": "box-data", "capacity": 500,
            "zone": {"name": zone}, "attachment_state": "unattached",
        }))
        .unwrap()
    }

    #[test]
    fn picks_zones() {
        let offered = profile(&["us-south-1", "us-south-2"]);
        assert_eq!(pick_zone(&offered, None).unwrap(), "us-south-1");
        assert_eq!(
            pick_zone(&offered, Some(&volume("us-south-2"))).unwrap(),
            "us-south-2"
        );
        assert!(pick_zone(&offered, Some(&volume("us-south-3"))).is_err());
        assert_eq!(pick_zone(&profile(&[]), None).unwrap(), "us-south-1");
    }
}
