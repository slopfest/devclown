// SPDX-License-Identifier: MIT

//! Getting a Fedora Cloud image into the VPC image service.
//!
//! Fedora Cloud is not in IBM's catalog, so the qcow2 has to travel: download
//! from Fedora, upload to an object storage bucket, authorize the image
//! service to read that, and import. All of it is skipped when the region
//! already has an image imported from the same file.

use std::thread;
use std::time::Duration;

use anyhow::{Result, bail};

use crate::api::{Api, need, wait_for};
use crate::arch::Arch;
use crate::cos::Cos;
use crate::fedora::{self, CloudImage};
use crate::platform;
use crate::vpc::{Image, Named, REGION, Vpc, reasons};
use crate::{PREFIX, report};

/// Statuses of an image whose import is still under way. It passes through
/// `partially_available` while it is usable in some zones but not yet all.
const IMPORTING: [&str; 2] = ["pending", "partially_available"];

/// Returns the image to boot `release` from, importing it first if need be.
/// `None` only in a dry run where an import would have been necessary.
pub fn ensure(
    api: &Api,
    vpc: &Vpc,
    group: Option<&Named>,
    arch: Arch,
    release: Option<u32>,
    dry_run: bool,
) -> Result<Option<Image>> {
    let source = fedora::resolve(api.http(), arch, release)?;
    let name = image_name(&source.filename);
    let images = vpc.private_images()?;

    // Any image made from the very same file will do, whoever imported it.
    let same_file = images.iter().find(|image| {
        image.status == "available"
            && image.arch() == Some(arch.ibm())
            && image.sha256() == Some(source.sha256.as_str())
    });
    if let Some(image) = same_file {
        report(
            "image",
            &image.name,
            &format!("exists, {}", source.filename),
        );
        return Ok(Some(image.clone()));
    }

    if let Some(image) = images.iter().find(|image| image.name == name) {
        match image.status.as_str() {
            "available" => {
                report("image", &name, "exists");
                return Ok(Some(image.clone()));
            }
            status if IMPORTING.contains(&status) && dry_run => {
                report("image", &name, "import in progress");
                return Ok(Some(image.clone()));
            }
            status if IMPORTING.contains(&status) => {
                let image = wait_available(vpc, &image.id)?;
                report("image", &name, "imported");
                return Ok(Some(image));
            }
            "failed" if dry_run => {
                report("image", &name, "import failed, would import again");
                return Ok(None);
            }
            "failed" => remove(vpc, &image.id)?,
            other => bail!("image {name} is {other}; wait or delete it, then try again"),
        }
    }

    if dry_run {
        let plan = format!("would upload {} and import it", source.filename);
        report("image", &name, &plan);
        return Ok(None);
    }
    import(
        api,
        vpc,
        need(group, "resource group")?,
        arch,
        &source,
        &name,
    )
    .map(Some)
}

fn import(
    api: &Api,
    vpc: &Vpc,
    group: &Named,
    arch: Arch,
    source: &CloudImage,
    name: &str,
) -> Result<Image> {
    let storage = platform::ensure_cos_instance(api, &group.id)?;
    let cos = Cos::new(api, &storage.guid);
    // Bucket names are global to all of IBM Cloud; the instance's GUID keeps ours unique.
    let suffix = storage.guid.get(..8).unwrap_or(&storage.guid);
    let bucket = format!("{PREFIX}-{REGION}-{suffix}");
    cos.ensure_bucket(&bucket)?;

    if cos.object_size(&bucket, &source.filename)? == Some(source.size) {
        report("image file", &source.filename, "already uploaded");
    } else {
        let path = fedora::download(api.http(), source)?;
        cos.upload(&bucket, &source.filename, &path, source.size)?;
        report("image file", &source.filename, "uploaded");
    }

    let new_policy = platform::ensure_image_policy(api, &storage.guid)?;
    let href = format!("cos://{REGION}/{bucket}/{}", source.filename);

    // A brand new authorization can take a little while to be honoured, so
    // in that case give the import a moment and a second and third chance.
    let mut attempts = if new_policy { 3 } else { 1 };
    loop {
        if new_policy {
            thread::sleep(Duration::from_secs(20));
        }
        attempts -= 1;
        let result = vpc
            .create_image(name, &href, arch.ibm_os(), &group.id)
            .and_then(|image| wait_available(vpc, &image.id));
        match result {
            Ok(image) => {
                report("image", name, "imported");
                return Ok(image);
            }
            Err(err) if attempts > 0 => {
                eprintln!("image import failed ({err:#}); trying again");
                if let Some(image) = vpc.private_images()?.iter().find(|i| i.name == name) {
                    remove(vpc, &image.id)?;
                }
            }
            Err(err) => return Err(err),
        }
    }
}

fn wait_available(vpc: &Vpc, id: &str) -> Result<Image> {
    wait_for(
        "waiting for the image import",
        Duration::from_secs(45 * 60),
        Duration::from_secs(10),
        || {
            let Some(image) = vpc.image(id)? else {
                bail!("the image disappeared while it was being imported");
            };
            match image.status.as_str() {
                "available" => Ok(Some(image)),
                status if IMPORTING.contains(&status) => Ok(None),
                other => bail!(
                    "importing image {} ended up {other}: {}",
                    image.name,
                    reasons(&image.status_reasons)
                ),
            }
        },
    )
}

/// Deletes an image and waits until its name is free again.
fn remove(vpc: &Vpc, id: &str) -> Result<()> {
    vpc.delete_image(id)?;
    wait_for(
        "waiting for the failed image to be deleted",
        Duration::from_secs(5 * 60),
        Duration::from_secs(5),
        || Ok(vpc.image(id)?.is_none().then_some(())),
    )
}

/// An IBM Cloud resource name (lowercase letters, digits and dashes, at
/// most 63 characters) derived from the image's file name.
fn image_name(filename: &str) -> String {
    let stem = filename.strip_suffix(".qcow2").unwrap_or(filename);
    let mut name = format!("{PREFIX}-");
    for c in stem.chars() {
        if c.is_ascii_alphanumeric() {
            name.push(c.to_ascii_lowercase());
        } else if !name.ends_with('-') {
            name.push('-');
        }
    }
    name.truncate(63);
    name.trim_end_matches('-').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_images_after_their_file() {
        assert_eq!(
            image_name("Fedora-Cloud-Base-Generic-45-1.4.x86_64.qcow2"),
            "devclown-fedora-cloud-base-generic-45-1-4-x86-64"
        );
        let long = image_name(&format!("{}.qcow2", "Very_Long.Name-".repeat(10)));
        assert!(long.len() <= 63);
        assert!(!long.ends_with('-'));
        assert!(!long.contains("--"));
    }
}
