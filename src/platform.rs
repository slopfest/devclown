// SPDX-License-Identifier: MIT

//! Account-level services: resource groups, the Cloud Object Storage service
//! instance, and IAM authorization between services.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::{Api, ApiError, wait_for};
use crate::vpc::Named;
use crate::{PREFIX, report};

const RESOURCE_CONTROLLER: &str = "https://resource-controller.cloud.ibm.com/v2";
const POLICIES_URL: &str = "https://iam.cloud.ibm.com/v1/policies";

/// Catalog IDs of Cloud Object Storage and its pay-as-you-go plan. IBM's own
/// documentation hardcodes them.
const COS_SERVICE: &str = "dff97f5c-bc5e-4455-b470-411c3edbe49c";
const COS_STANDARD_PLAN: &str = "744bfc56-d12c-4866-88d5-dac9139e0e5d";

const READER_ROLE: &str = "crn:v1:bluemix:public:iam::::serviceRole:Reader";

#[derive(Debug, Deserialize)]
struct Group {
    id: String,
    name: String,
    #[serde(default)]
    default: bool,
    #[serde(default)]
    state: String,
}

/// The resource group new resources go into: one named after this tool if
/// there is one, else the account's default group, else a new one. `None`
/// only in a dry run that would have had to create it.
pub fn resource_group(api: &Api, dry_run: bool) -> Result<Option<Named>> {
    let account = api.account_id()?;
    let url = format!("{RESOURCE_CONTROLLER}/resource_groups");
    let mut body = api.get(&url, &[("account_id", &account)])?;
    let groups: Vec<Group> = serde_json::from_value(body["resources"].take())
        .context("unexpected list of resource groups")?;

    if let Some(group) = choose_group(&groups) {
        report("resource group", &group.name, "exists");
        return Ok(Some(Named {
            id: group.id.clone(),
            name: group.name.clone(),
        }));
    }
    if dry_run {
        report("resource group", PREFIX, "would create");
        return Ok(None);
    }
    let created = api
        .post(&url, &[], &json!({"name": PREFIX, "account_id": account}))
        .context("this account has no usable resource group and creating one failed")?;
    let id = created["id"]
        .as_str()
        .ok_or_else(|| anyhow!("the new resource group has no id"))?;
    report("resource group", PREFIX, "created");
    Ok(Some(Named {
        id: id.to_string(),
        name: PREFIX.to_string(),
    }))
}

fn choose_group(groups: &[Group]) -> Option<&Group> {
    let active = || {
        groups
            .iter()
            .filter(|g| g.state.eq_ignore_ascii_case("active"))
    };
    active()
        .find(|g| g.name == PREFIX)
        .or_else(|| active().find(|g| g.default))
}

#[derive(Debug, Deserialize)]
pub struct CosInstance {
    pub guid: String,
    name: String,
    #[serde(default)]
    state: String,
    /// The resource group it is in.
    #[serde(default)]
    resource_group_id: String,
}

fn cos_instances(api: &Api) -> Result<Vec<CosInstance>> {
    let url = format!("{RESOURCE_CONTROLLER}/resource_instances");
    let query = [
        ("resource_id", COS_SERVICE),
        ("type", "service_instance"),
        ("name", PREFIX),
    ];
    let mut body = api.get(&url, &query)?;
    let instances: Vec<CosInstance> = serde_json::from_value(body["resources"].take())
        .context("unexpected list of object storage instances")?;
    Ok(instances.into_iter().filter(|i| i.name == PREFIX).collect())
}

/// Finds or creates the object storage instance that image files go through.
pub fn ensure_cos_instance(api: &Api, group: &str) -> Result<CosInstance> {
    let active = |instances: Vec<CosInstance>| instances.into_iter().find(|i| i.state == "active");

    let existing = cos_instances(api)?;
    let provisioning = !existing.is_empty();
    if let Some(instance) = active(existing) {
        report("object storage", PREFIX, "exists");
        return Ok(instance);
    }
    if !provisioning {
        let url = format!("{RESOURCE_CONTROLLER}/resource_instances");
        api.post(
            &url,
            &[],
            &json!({
                "name": PREFIX,
                "target": "global",
                "resource_group": group,
                "resource_plan_id": COS_STANDARD_PLAN,
            }),
        )
        .context("creating a Cloud Object Storage instance")?;
    }
    let instance = wait_for(
        "waiting for the object storage instance",
        Duration::from_secs(5 * 60),
        Duration::from_secs(5),
        || Ok(active(cos_instances(api)?)),
    )?;
    report("object storage", PREFIX, "created");
    Ok(instance)
}

/// Makes sure the VPC image service may read from the object storage
/// instance `storage`. Returns whether a new authorization was created.
pub fn ensure_image_policy(api: &Api, storage: &CosInstance) -> Result<bool> {
    let cos_guid = storage.guid.as_str();
    let account = api.account_id()?;
    let query = [
        ("account_id", account.as_str()),
        ("type", "authorization"),
        ("state", "active"),
    ];
    let body = api.get(POLICIES_URL, &query)?;
    let covered = body["policies"].as_array().is_some_and(|policies| {
        policies
            .iter()
            .any(|p| policy_covers(p, &account, cos_guid, &storage.resource_group_id))
    });
    if covered {
        report("authorization", "image service -> object storage", "exists");
        return Ok(false);
    }

    let subject = [
        ("accountId", account.as_str()),
        ("serviceName", "is"),
        ("resourceType", "image"),
    ];
    let resource = [
        ("accountId", account.as_str()),
        ("serviceName", "cloud-object-storage"),
        ("serviceInstance", cos_guid),
    ];
    let attributes = |pairs: &[(&str, &str)]| -> Value {
        pairs
            .iter()
            .map(|(name, value)| json!({"name": name, "value": value}))
            .collect()
    };
    let policy = json!({
        "type": "authorization",
        "subjects": [{"attributes": attributes(&subject)}],
        "roles": [{"role_id": READER_ROLE}],
        "resources": [{"attributes": attributes(&resource)}],
    });
    match api.post(POLICIES_URL, &[], &policy) {
        Ok(_) => {
            report(
                "authorization",
                "image service -> object storage",
                "created",
            );
            Ok(true)
        }
        // Someone got there first (or the listing above was paged).
        Err(err) if ApiError::status_of(&err) == Some(409) => Ok(false),
        Err(err) => Err(err).context("authorizing the VPC image service to read object storage"),
    }
}

/// Whether `policy` already lets every VPC image in `account` read the
/// object storage instance `cos_guid` in resource group `cos_group`: by
/// naming it, by covering its resource group (as `scripts/setup-iam` does,
/// that being the one kind those who use the group alone get to see), or by
/// covering all of them.
fn policy_covers(policy: &Value, account: &str, cos_guid: &str, cos_group: &str) -> bool {
    fn attributes(entry: &Value) -> HashMap<&str, &str> {
        entry["attributes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|a| Some((a["name"].as_str()?, a["value"].as_str()?)))
            .collect()
    }
    let any = |section: &str, matches: &dyn Fn(HashMap<&str, &str>) -> bool| {
        policy[section]
            .as_array()
            .is_some_and(|entries| entries.iter().any(|e| matches(attributes(e))))
    };

    let grants_read = policy["roles"].as_array().is_some_and(|roles| {
        roles
            .iter()
            .filter_map(|r| r["role_id"].as_str())
            .any(|id| {
                [
                    ":serviceRole:Reader",
                    ":serviceRole:Writer",
                    ":serviceRole:Manager",
                ]
                .iter()
                .any(|role| id.ends_with(role))
            })
    });
    let from_images = any("subjects", &|a| {
        a.get("serviceName") == Some(&"is")
            && a.get("resourceType") == Some(&"image")
            && a.get("accountId") == Some(&account)
            && a.len() == 3
    });
    let to_storage = any("resources", &|a| {
        let scoped = a.keys().all(|k| {
            [
                "accountId",
                "serviceName",
                "serviceInstance",
                "resourceGroupId",
            ]
            .contains(k)
        });
        a.get("serviceName") == Some(&"cloud-object-storage")
            && scoped
            && a.get("serviceInstance")
                .is_none_or(|guid| *guid == cos_guid)
            && a.get("resourceGroupId")
                .is_none_or(|group| *group == cos_group)
    });
    grants_read && from_images && to_storage
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(name: &str, default: bool, state: &str) -> Group {
        Group {
            id: format!("id-{name}"),
            name: name.to_string(),
            default,
            state: state.to_string(),
        }
    }

    #[test]
    fn prefers_own_group_then_default() {
        let groups = [
            group("power", false, "ACTIVE"),
            group("Default", true, "ACTIVE"),
        ];
        assert_eq!(choose_group(&groups).unwrap().name, "Default");

        let groups = [
            group("Default", true, "ACTIVE"),
            group(PREFIX, false, "ACTIVE"),
        ];
        assert_eq!(choose_group(&groups).unwrap().name, PREFIX);

        let groups = [
            group("power", false, "ACTIVE"),
            group("Default", true, "SUSPENDED"),
        ];
        assert!(choose_group(&groups).is_none());
        assert!(choose_group(&[]).is_none());
    }

    fn policy(role: &str, subject: Value, resource: Value) -> Value {
        json!({
            "type": "authorization",
            "roles": [{"role_id": format!("crn:v1:bluemix:public:iam::::serviceRole:{role}")}],
            "subjects": [{"attributes": subject}],
            "resources": [{"attributes": resource}],
        })
    }

    fn images() -> Value {
        json!([
            {"name": "accountId", "value": "acct"},
            {"name": "serviceName", "value": "is"},
            {"name": "resourceType", "value": "image"},
        ])
    }

    fn storage(instance: Option<&str>) -> Value {
        let mut attrs = vec![
            json!({"name": "accountId", "value": "acct"}),
            json!({"name": "serviceName", "value": "cloud-object-storage"}),
        ];
        if let Some(guid) = instance {
            attrs.push(json!({"name": "serviceInstance", "value": guid}));
        }
        Value::Array(attrs)
    }

    fn storage_in(group: &str) -> Value {
        let mut attrs = storage(None);
        attrs
            .as_array_mut()
            .unwrap()
            .push(json!({"name": "resourceGroupId", "value": group}));
        attrs
    }

    /// Whether `policy` covers the instance `guid-1` in the group `group-1`.
    fn covers(policy: &Value) -> bool {
        policy_covers(policy, "acct", "guid-1", "group-1")
    }

    #[test]
    fn recognises_covering_policies() {
        // account-wide, as the console creates it
        assert!(covers(&policy("Reader", images(), storage(None))));
        // scoped to this instance
        assert!(covers(&policy("Writer", images(), storage(Some("guid-1")))));
        // scoped to the resource group it is in, as scripts/setup-iam does it
        assert!(covers(&policy("Reader", images(), storage_in("group-1"))));
    }

    #[test]
    fn rejects_policies_that_do_not_cover() {
        // another instance
        assert!(!covers(&policy(
            "Reader",
            images(),
            storage(Some("guid-2"))
        )));
        // another resource group
        assert!(!covers(&policy("Reader", images(), storage_in("group-2"))));
        // a role that cannot read objects
        assert!(!covers(&policy("Viewer", images(), storage(None))));
        // another source service
        let flow_logs = json!([
            {"name": "accountId", "value": "acct"},
            {"name": "serviceName", "value": "is"},
            {"name": "resourceType", "value": "flow-log-collector"},
        ]);
        assert!(!covers(&policy("Reader", flow_logs, storage(None))));
        // narrowed to a single bucket
        let mut bucket = storage(Some("guid-1"));
        bucket
            .as_array_mut()
            .unwrap()
            .push(json!({"name": "resource", "value": "other-bucket"}));
        assert!(!covers(&policy("Reader", images(), bucket)));
    }
}
