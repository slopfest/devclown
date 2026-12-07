// SPDX-License-Identifier: MIT

//! The slice of the IBM Cloud VPC API that devclown uses.

use anyhow::{Context, Result, anyhow, bail};
use reqwest::Method;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::api::{Api, ApiError};

pub const REGION: &str = "us-south";

/// Responses are pinned to the behaviour of this API version. Security group
/// rules, for one, changed shape at 2025-12-09.
const API_VERSION: &str = "2026-11-01";
const QUERY: [(&str, &str); 2] = [("version", API_VERSION), ("generation", "2")];

#[derive(Debug, Clone, Deserialize)]
pub struct Named {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Name {
    pub name: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Reason {
    #[serde(default)]
    pub code: String,
    #[serde(default)]
    pub message: String,
}

/// Renders status reasons for an error message.
pub fn reasons(reasons: &[Reason]) -> String {
    if reasons.is_empty() {
        return "no reason given".to_string();
    }
    reasons
        .iter()
        .map(|r| format!("{} ({})", r.message, r.code))
        .collect::<Vec<_>>()
        .join("; ")
}

/// A profile property, which the API wraps as `{"type": "fixed", "value": N}`
/// or as a range/enum with a `default`.
#[derive(Debug, Default, Deserialize)]
pub struct Setting<T> {
    value: Option<T>,
    default: Option<T>,
}

impl<T> Setting<T> {
    fn get(&self) -> Option<&T> {
        self.value.as_ref().or(self.default.as_ref())
    }
}

#[derive(Debug, Deserialize)]
pub struct ProfileDisk {
    #[serde(default)]
    quantity: Setting<u64>,
    #[serde(default)]
    size: Setting<u64>,
}

#[derive(Debug, Deserialize)]
pub struct Profile {
    pub name: String,
    #[serde(default)]
    pub zones: Vec<Name>,
    #[serde(default)]
    disks: Vec<ProfileDisk>,
    #[serde(default)]
    vcpu_architecture: Setting<String>,
}

impl Profile {
    pub fn arch(&self) -> Option<&str> {
        self.vcpu_architecture.get().map(String::as_str)
    }

    /// The size in GB of each instance storage disk the profile comes with.
    pub fn instance_disks(&self) -> Result<Vec<u64>> {
        let mut sizes = Vec::new();
        for disk in &self.disks {
            match (disk.quantity.get(), disk.size.get()) {
                (Some(&quantity), Some(&size)) => {
                    sizes.extend(std::iter::repeat_n(size, quantity as usize))
                }
                _ => bail!(
                    "profile {} has instance storage of no fixed size, which is not supported",
                    self.name
                ),
            }
        }
        Ok(sizes)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Key {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub fingerprint: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Network {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub status: String,
    // What every VPC is born with.
    pub default_network_acl: Option<Named>,
    pub default_routing_table: Option<Named>,
    pub default_security_group: Option<Named>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AddressPrefix {
    pub id: String,
    pub name: String,
    pub zone: Name,
    #[serde(default)]
    pub is_default: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Subnet {
    pub id: String,
    pub name: String,
    pub vpc: Named,
    #[serde(default)]
    pub status: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SecurityGroup {
    pub id: String,
    pub name: String,
    pub vpc: Named,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct Checksums {
    sha256: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct ImageFile {
    checksums: Option<Checksums>,
}

#[derive(Debug, Clone, Deserialize)]
struct OperatingSystem {
    architecture: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Image {
    pub id: String,
    pub name: String,
    pub status: String,
    #[serde(default)]
    pub status_reasons: Vec<Reason>,
    #[serde(default)]
    file: ImageFile,
    operating_system: Option<OperatingSystem>,
}

impl Image {
    /// Checksum of the file the image was imported from, once known.
    pub fn sha256(&self) -> Option<&str> {
        self.file.checksums.as_ref()?.sha256.as_deref()
    }

    pub fn arch(&self) -> Option<&str> {
        Some(self.operating_system.as_ref()?.architecture.as_str())
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Volume {
    pub id: String,
    pub name: String,
    pub capacity: u64,
    pub zone: Name,
    #[serde(default)]
    pub attachment_state: String,
}

#[derive(Debug, Clone, Deserialize)]
struct NetworkAttachment {
    virtual_network_interface: Named,
}

#[derive(Debug, Clone, Deserialize)]
struct VolumeAttachment {
    /// Not there yet in what creating an instance answers with.
    volume: Option<Named>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Instance {
    pub id: String,
    pub name: String,
    pub status: String,
    pub zone: Name,
    pub profile: Name,
    pub vpc: Named,
    #[serde(default)]
    pub status_reasons: Vec<Reason>,
    /// Instance storage disks.
    #[serde(default)]
    pub disks: Vec<Named>,
    primary_network_attachment: Option<NetworkAttachment>,
    boot_volume_attachment: Option<VolumeAttachment>,
}

impl Instance {
    /// The volume the instance boots from, which is deleted along with it.
    pub fn boot_volume(&self) -> Option<&str> {
        let volume = self.boot_volume_attachment.as_ref()?.volume.as_ref()?;
        Some(volume.id.as_str())
    }

    /// The virtual network interface that floating IPs attach to.
    pub fn vni(&self) -> Result<&str> {
        match &self.primary_network_attachment {
            Some(attachment) => Ok(&attachment.virtual_network_interface.id),
            None => bail!("instance {} has no primary network attachment", self.name),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct Target {
    pub id: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FloatingIp {
    pub id: String,
    pub name: String,
    pub address: String,
    pub target: Option<Target>,
}

pub struct Vpc<'a> {
    api: &'a Api,
    base: String,
}

impl<'a> Vpc<'a> {
    pub fn new(api: &'a Api) -> Self {
        Self {
            api,
            base: format!("https://{REGION}.iaas.cloud.ibm.com/v1"),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}/{path}", self.base)
    }

    fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        decode(self.api.get(&self.url(path), &QUERY)?)
    }

    /// Like `get`, but a missing resource is `None` instead of an error.
    fn find<T: DeserializeOwned>(&self, path: &str) -> Result<Option<T>> {
        match self.get(path) {
            Ok(value) => Ok(Some(value)),
            Err(err) if ApiError::status_of(&err) == Some(404) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Fetches every page of a collection; `key` is the member holding the items.
    fn list<T: DeserializeOwned>(&self, path: &str, key: &str) -> Result<Vec<T>> {
        let mut items = Vec::new();
        let mut url = self.url(path);
        let mut query = QUERY.to_vec();
        query.push(("limit", "100"));
        loop {
            let mut page = self.api.get(&url, &query)?;
            let batch = page.get_mut(key).map(Value::take).unwrap_or(Value::Null);
            if !batch.is_null() {
                items.extend(decode::<Vec<T>>(batch)?);
            }
            // The link to the next page carries the cursor and page size
            // but not the version parameters.
            match page.pointer("/next/href").and_then(Value::as_str) {
                Some(next) => {
                    url = next.to_string();
                    query = QUERY.to_vec();
                }
                None => return Ok(items),
            }
        }
    }

    fn post<T: DeserializeOwned>(&self, path: &str, body: &Value) -> Result<T> {
        decode(self.api.post(&self.url(path), &QUERY, body)?)
    }

    fn patch<T: DeserializeOwned>(&self, path: &str, body: &Value) -> Result<T> {
        decode(
            self.api
                .send(Method::PATCH, &self.url(path), &QUERY, Some(body))?,
        )
    }

    /// Renames the resource at `path`. IBM Cloud makes up a name for
    /// anything created without one, and for what comes with a VPC or an
    /// instance there is no other way to choose it.
    pub fn rename(&self, path: &str, name: &str) -> Result<()> {
        self.patch::<Value>(path, &json!({"name": name}))?;
        Ok(())
    }

    /// Deletes a resource; one that is already gone is not an error.
    fn delete(&self, path: &str) -> Result<()> {
        match self.api.send(Method::DELETE, &self.url(path), &QUERY, None) {
            Ok(_) => Ok(()),
            Err(err) if ApiError::status_of(&err) == Some(404) => Ok(()),
            Err(err) => Err(err),
        }
    }

    pub fn profile(&self, name: &str) -> Result<Option<Profile>> {
        self.find(&format!("instance/profiles/{name}"))
    }

    pub fn keys(&self) -> Result<Vec<Key>> {
        self.list("keys", "keys")
    }

    pub fn create_key(&self, name: &str, public_key: &str, kind: &str, group: &str) -> Result<Key> {
        self.post(
            "keys",
            &json!({
                "name": name,
                "public_key": public_key,
                "type": kind,
                "resource_group": {"id": group},
            }),
        )
    }

    pub fn networks(&self) -> Result<Vec<Network>> {
        self.list("vpcs", "vpcs")
    }

    pub fn network(&self, id: &str) -> Result<Network> {
        self.get(&format!("vpcs/{id}"))
    }

    pub fn create_network(&self, name: &str, group: &str) -> Result<Network> {
        self.post(
            "vpcs",
            &json!({
                "name": name,
                "address_prefix_management": "auto",
                "resource_group": {"id": group},
            }),
        )
    }

    pub fn address_prefixes(&self, vpc: &str) -> Result<Vec<AddressPrefix>> {
        self.list(&format!("vpcs/{vpc}/address_prefixes"), "address_prefixes")
    }

    pub fn subnets(&self) -> Result<Vec<Subnet>> {
        self.list("subnets", "subnets")
    }

    pub fn subnet(&self, id: &str) -> Result<Subnet> {
        self.get(&format!("subnets/{id}"))
    }

    pub fn create_subnet(&self, name: &str, vpc: &str, zone: &str, group: &str) -> Result<Subnet> {
        self.post(
            "subnets",
            &json!({
                "name": name,
                "vpc": {"id": vpc},
                "zone": {"name": zone},
                "total_ipv4_address_count": 256,
                "resource_group": {"id": group},
            }),
        )
    }

    pub fn security_groups(&self) -> Result<Vec<SecurityGroup>> {
        self.list("security_groups", "security_groups")
    }

    pub fn create_security_group(
        &self,
        name: &str,
        vpc: &str,
        group: &str,
        rules: Vec<Value>,
    ) -> Result<SecurityGroup> {
        self.post(
            "security_groups",
            &json!({
                "name": name,
                "vpc": {"id": vpc},
                "resource_group": {"id": group},
                "rules": rules,
            }),
        )
    }

    pub fn delete_security_group(&self, id: &str) -> Result<()> {
        self.delete(&format!("security_groups/{id}"))
    }

    /// Images owned by this account (as opposed to IBM's catalog).
    pub fn private_images(&self) -> Result<Vec<Image>> {
        self.list("images?visibility=private", "images")
    }

    pub fn image(&self, id: &str) -> Result<Option<Image>> {
        self.find(&format!("images/{id}"))
    }

    /// Starts importing an image from `href`, a `cos://region/bucket/object` URL.
    pub fn create_image(&self, name: &str, href: &str, os: &str, group: &str) -> Result<Image> {
        self.post(
            "images",
            &json!({
                "name": name,
                "file": {"href": href},
                "operating_system": {"name": os},
                "resource_group": {"id": group},
            }),
        )
    }

    pub fn delete_image(&self, id: &str) -> Result<()> {
        self.delete(&format!("images/{id}"))
    }

    pub fn volumes(&self) -> Result<Vec<Volume>> {
        self.list("volumes", "volumes")
    }

    pub fn volume(&self, id: &str) -> Result<Option<Volume>> {
        self.find(&format!("volumes/{id}"))
    }

    pub fn delete_volume(&self, id: &str) -> Result<()> {
        self.delete(&format!("volumes/{id}"))
    }

    pub fn instances(&self) -> Result<Vec<Instance>> {
        self.list("instances", "instances")
    }

    pub fn instance(&self, id: &str) -> Result<Option<Instance>> {
        self.find(&format!("instances/{id}"))
    }

    pub fn create_instance(&self, prototype: &Value) -> Result<Instance> {
        self.post("instances", prototype)
    }

    pub fn delete_instance(&self, id: &str) -> Result<()> {
        self.delete(&format!("instances/{id}"))
    }

    /// Requests a `start` or `stop`.
    pub fn instance_action(&self, id: &str, action: &str) -> Result<()> {
        self.post::<Value>(
            &format!("instances/{id}/actions"),
            &json!({"type": action}),
        )?;
        Ok(())
    }

    /// A virtual network interface, such as the one an instance is created
    /// with; `None` once it is gone.
    pub fn virtual_network_interface(&self, id: &str) -> Result<Option<Named>> {
        self.find(&format!("virtual_network_interfaces/{id}"))
    }

    pub fn floating_ips(&self) -> Result<Vec<FloatingIp>> {
        self.list("floating_ips", "floating_ips")
    }

    /// Reserves a floating IP attached to the virtual network interface `target`.
    pub fn create_floating_ip(&self, name: &str, group: &str, target: &str) -> Result<FloatingIp> {
        self.post(
            "floating_ips",
            &json!({
                "name": name,
                "resource_group": {"id": group},
                "target": {"id": target},
            }),
        )
    }

    /// Attaches an existing, unattached floating IP to `target`.
    pub fn bind_floating_ip(&self, id: &str, target: &str) -> Result<FloatingIp> {
        self.patch(
            &format!("floating_ips/{id}"),
            &json!({"target": {"id": target}}),
        )
    }

    pub fn delete_floating_ip(&self, id: &str) -> Result<()> {
        self.delete(&format!("floating_ips/{id}"))
    }
}

fn decode<T: DeserializeOwned>(value: Value) -> Result<T> {
    serde_json::from_value(value)
        .map_err(|err| anyhow!(err))
        .context("unexpected response from the VPC API")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_profile_disks_and_arch() {
        let profile: Profile = serde_json::from_value(json!({
            "name": "hx4da-16x64",
            "vcpu_architecture": {"type": "fixed", "value": "amd64"},
            "zones": [{"name": "us-south-1", "href": "x"}, {"name": "us-south-2", "href": "y"}],
            "disks": [{
                "quantity": {"type": "fixed", "value": 2},
                "size": {"type": "fixed", "value": 520},
                "supported_interface_types": {"default": "virtio_blk", "type": "enum", "values": ["virtio_blk"]},
            }],
        }))
        .unwrap();
        assert_eq!(profile.arch(), Some("amd64"));
        assert_eq!(profile.instance_disks().unwrap(), vec![520, 520]);
        assert_eq!(profile.zones[0].name, "us-south-1");
    }

    #[test]
    fn profile_without_instance_storage() {
        let profile: Profile = serde_json::from_value(json!({
            "name": "bx2-2x8",
            "vcpu_architecture": {"default": "amd64", "type": "enum", "values": ["amd64"]},
            "disks": [],
        }))
        .unwrap();
        assert_eq!(profile.arch(), Some("amd64"));
        assert!(profile.instance_disks().unwrap().is_empty());
    }

    #[test]
    fn reads_what_goes_with_an_instance() {
        let instance: Instance = serde_json::from_value(json!({
            "id": "0717_0123abcd", "name": "devclown-alice", "status": "running",
            "zone": {"name": "us-south-1"}, "profile": {"name": "hx4da-16x64"},
            "vpc": {"id": "r006-n", "name": "devclown"},
            "primary_network_attachment": {
                "id": "0717-a", "name": "eth0",
                "virtual_network_interface": {"id": "0717-vni", "name": "devclown-alice"},
            },
            "boot_volume_attachment": {
                "id": "0717-b", "name": "devclown-alice-boot",
                "volume": {"id": "r006-boot", "name": "devclown-alice-boot"},
            },
        }))
        .unwrap();
        assert_eq!(instance.vni().unwrap(), "0717-vni");
        assert_eq!(instance.boot_volume(), Some("r006-boot"));

        // As creating an instance answers: the boot volume is still to come.
        let fresh: Instance = serde_json::from_value(json!({
            "id": "0717_1", "name": "devclown-bob", "status": "pending",
            "zone": {"name": "us-south-1"}, "profile": {"name": "hx4da-16x64"},
            "vpc": {"id": "r006-n", "name": "devclown"},
            "primary_network_attachment": {
                "id": "0717-a", "name": "eth0",
                "virtual_network_interface": {"id": "0717-vni", "name": "devclown-bob"},
            },
            "boot_volume_attachment": {"id": "0717-b", "name": "devclown-bob-boot"},
        }))
        .unwrap();
        assert_eq!(fresh.vni().unwrap(), "0717-vni");
        assert_eq!(fresh.boot_volume(), None);

        let bare: Instance = serde_json::from_value(json!({
            "id": "0717_2", "name": "devclown-bob", "status": "pending",
            "zone": {"name": "us-south-1"}, "profile": {"name": "hx4da-16x64"},
            "vpc": {"id": "r006-n", "name": "devclown"},
        }))
        .unwrap();
        assert!(bare.vni().is_err());
        assert_eq!(bare.boot_volume(), None);
    }

    #[test]
    fn reads_image_checksum() {
        let image: Image = serde_json::from_value(json!({
            "id": "r006-1", "name": "f45-cloud", "status": "available",
            "file": {"size": 1, "checksums": {"sha256": "50bd"}},
            "operating_system": {"name": "generic-operating-system-amd64", "architecture": "amd64"},
        }))
        .unwrap();
        assert_eq!(image.sha256(), Some("50bd"));
        assert_eq!(image.arch(), Some("amd64"));

        let pending: Image =
            serde_json::from_value(json!({"id": "r006-2", "name": "x", "status": "pending", "file": {}}))
                .unwrap();
        assert_eq!(pending.sha256(), None);
    }
}
