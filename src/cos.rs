// SPDX-License-Identifier: MIT

//! Cloud Object Storage through its S3-compatible API, just enough to park
//! an image file where the VPC image service can import it from.

use std::fs::File;
use std::path::Path;

use anyhow::{Context, Result, bail};
use reqwest::Method;
use reqwest::blocking::{Body, RequestBuilder};
use reqwest::header::CONTENT_LENGTH;

use crate::api::{Api, ApiError};
use crate::fedora::{TRANSFER_TIMEOUT, transfer_bar};
use crate::report;
use crate::vpc::REGION;

pub struct Cos<'a> {
    api: &'a Api,
    instance: &'a str,
    endpoint: String,
}

impl<'a> Cos<'a> {
    /// `instance` is the GUID of the object storage service instance.
    pub fn new(api: &'a Api, instance: &'a str) -> Self {
        Self {
            api,
            instance,
            endpoint: format!("https://s3.{REGION}.cloud-object-storage.appdomain.cloud"),
        }
    }

    fn request(&self, method: Method, path: &str) -> Result<RequestBuilder> {
        Ok(self
            .api
            .http()
            .request(method, format!("{}/{path}", self.endpoint))
            .bearer_auth(self.api.bearer()?)
            .header("ibm-service-instance-id", self.instance))
    }

    /// Creates the bucket unless this instance already has it.
    pub fn ensure_bucket(&self, bucket: &str) -> Result<()> {
        let url = format!("{}/{bucket}", self.endpoint);
        let status = self
            .request(Method::HEAD, bucket)?
            .send()
            .with_context(|| format!("HEAD {url}"))?
            .status();
        match status.as_u16() {
            200 => {
                report("bucket", bucket, "exists");
                return Ok(());
            }
            404 => {}
            403 => bail!("bucket name {bucket} is taken by another account"),
            other => return Err(ApiError::new(&Method::HEAD, &url, other, "").into()),
        }

        let location = format!(
            "<CreateBucketConfiguration><LocationConstraint>{REGION}-smart</LocationConstraint></CreateBucketConfiguration>"
        );
        let response = self
            .request(Method::PUT, bucket)?
            .body(location)
            .send()
            .with_context(|| format!("PUT {url}"))?;
        let status = response.status();
        let body = response.text().unwrap_or_default();
        if !status.is_success() && !body.contains("BucketAlreadyOwnedByYou") {
            return Err(ApiError::new(&Method::PUT, &url, status.as_u16(), &body).into());
        }
        report("bucket", bucket, "created");
        Ok(())
    }

    /// Size of an object, or `None` if it does not exist.
    pub fn object_size(&self, bucket: &str, key: &str) -> Result<Option<u64>> {
        let url = format!("{}/{bucket}/{key}", self.endpoint);
        let response = self
            .request(Method::HEAD, &format!("{bucket}/{key}"))?
            .send()
            .with_context(|| format!("HEAD {url}"))?;
        match response.status().as_u16() {
            200 => Ok(response
                .headers()
                .get(CONTENT_LENGTH)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.parse().ok())),
            404 => Ok(None),
            other => Err(ApiError::new(&Method::HEAD, &url, other, "").into()),
        }
    }

    /// Uploads a file of `size` bytes in a single request (the limit is 5 GB).
    pub fn upload(&self, bucket: &str, key: &str, path: &Path, size: u64) -> Result<()> {
        let url = format!("{}/{bucket}/{key}", self.endpoint);
        let file = File::open(path).with_context(|| format!("reading {}", path.display()))?;
        let progress = transfer_bar(size, "uploading");
        let response = self
            .request(Method::PUT, &format!("{bucket}/{key}"))?
            .timeout(TRANSFER_TIMEOUT)
            .body(Body::sized(progress.wrap_read(file), size))
            .send();
        progress.finish_and_clear();
        let response = response.with_context(|| format!("PUT {url}"))?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().unwrap_or_default();
            return Err(ApiError::new(&Method::PUT, &url, status.as_u16(), &body).into());
        }
        Ok(())
    }
}
