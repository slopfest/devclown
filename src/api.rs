// SPDX-License-Identifier: MIT

//! Authenticated JSON-over-HTTP plumbing shared by every IBM Cloud service.

use std::fmt;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use indicatif::{ProgressBar, ProgressStyle};
use reqwest::Method;
use reqwest::blocking::Client;
use reqwest::header::{ACCEPT, CONTENT_TYPE};
use serde_json::Value;

use crate::auth::Auth;

/// A request the service answered with an error status.
#[derive(Debug)]
pub struct ApiError {
    pub status: u16,
    pub code: String,
    pub message: String,
    request: String,
}

impl ApiError {
    pub fn new(method: &Method, url: &str, status: u16, body: &str) -> Self {
        let (code, message) = describe(body);
        let url = url.split('?').next().unwrap_or(url);
        Self {
            status,
            code,
            message,
            request: format!("{method} {url}"),
        }
    }

    /// The API error behind `err`, if that is what it is.
    pub fn of(err: &anyhow::Error) -> Option<&ApiError> {
        err.chain().find_map(|cause| cause.downcast_ref())
    }

    pub fn status_of(err: &anyhow::Error) -> Option<u16> {
        Self::of(err).map(|e| e.status)
    }
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} failed with HTTP {}", self.request, self.status)?;
        if !self.code.is_empty() {
            write!(f, " ({})", self.code)?;
        }
        if !self.message.is_empty() {
            write!(f, ": {}", self.message)?;
        }
        Ok(())
    }
}

impl std::error::Error for ApiError {}

/// Pulls an error code and message out of whichever shape the service used.
fn describe(body: &str) -> (String, String) {
    let text = |v: Option<&Value>| v.and_then(Value::as_str).unwrap_or_default().to_string();
    if let Ok(v) = serde_json::from_str::<Value>(body) {
        // VPC, IAM policy management: {"errors": [{"code", "message"}]}
        if let Some(e) = v.pointer("/errors/0") {
            return (text(e.get("code")), text(e.get("message")));
        }
        // IAM token service: {"errorCode", "errorMessage"}
        if v.get("errorMessage").is_some() {
            return (text(v.get("errorCode")), text(v.get("errorMessage")));
        }
        // Resource controller and manager: {"error_code", "message"}
        if v.get("message").is_some() {
            return (text(v.get("error_code")), text(v.get("message")));
        }
    }
    // Object storage answers in XML.
    if let (Some(code), Some(message)) = (xml_tag(body, "Code"), xml_tag(body, "Message")) {
        return (code, message);
    }
    (String::new(), body.trim().chars().take(300).collect())
}

fn xml_tag(body: &str, tag: &str) -> Option<String> {
    let start = body.find(&format!("<{tag}>"))? + tag.len() + 2;
    let len = body[start..].find(&format!("</{tag}>"))?;
    Some(body[start..start + len].to_string())
}

pub struct Api {
    http: Client,
    auth: Auth,
}

impl Api {
    pub fn new() -> Result<Self> {
        let http = Client::builder()
            .user_agent(concat!("devclown/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(Duration::from_secs(20))
            .timeout(Duration::from_secs(60))
            .build()?;
        let auth = Auth::from_env(http.clone())?;
        Ok(Self { http, auth })
    }

    /// The underlying client, for requests that are not JSON APIs.
    pub fn http(&self) -> &Client {
        &self.http
    }

    pub fn bearer(&self) -> Result<String> {
        self.auth.bearer()
    }

    pub fn account_id(&self) -> Result<String> {
        self.auth.account_id()
    }

    /// Sends a JSON request and returns the decoded response body (`Null`
    /// when there is none). GETs are retried on transport errors, rate
    /// limiting and server errors; nothing else is, since it may not be safe.
    pub fn send(
        &self,
        method: Method,
        url: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<Value> {
        let attempts = if method == Method::GET { 3 } else { 1 };
        let mut attempt = 1;
        loop {
            let mut request = self
                .http
                .request(method.clone(), url)
                .bearer_auth(self.bearer()?)
                .header(ACCEPT, "application/json")
                .query(query);
            if method == Method::PATCH {
                // What IBM Cloud documents for updates; `json` below leaves
                // a content type that is already set alone.
                request = request.header(CONTENT_TYPE, "application/merge-patch+json");
            }
            if let Some(body) = body {
                request = request.json(body);
            }
            let retry = attempt < attempts;
            match request.send() {
                Ok(response) => {
                    let status = response.status();
                    if retry && (status.as_u16() == 429 || status.is_server_error()) {
                        // fall through to the backoff below
                    } else {
                        let text = response
                            .text()
                            .with_context(|| format!("reading the response to {method} {url}"))?;
                        if !status.is_success() {
                            return Err(ApiError::new(&method, url, status.as_u16(), &text).into());
                        }
                        if text.trim().is_empty() {
                            return Ok(Value::Null);
                        }
                        return serde_json::from_str(&text)
                            .with_context(|| format!("{method} {url} did not return JSON"));
                    }
                }
                Err(err) if !retry => {
                    return Err(err).with_context(|| format!("{method} {url}"));
                }
                Err(_) => {}
            }
            thread::sleep(Duration::from_secs(2 * attempt));
            attempt += 1;
        }
    }

    pub fn get(&self, url: &str, query: &[(&str, &str)]) -> Result<Value> {
        self.send(Method::GET, url, query, None)
    }

    pub fn post(&self, url: &str, query: &[(&str, &str)], body: &Value) -> Result<Value> {
        self.send(Method::POST, url, query, Some(body))
    }
}

/// Polls until `poll` yields a value, showing a spinner with the elapsed time.
pub fn wait_for<T>(
    what: &str,
    timeout: Duration,
    interval: Duration,
    mut poll: impl FnMut() -> Result<Option<T>>,
) -> Result<T> {
    let spinner = ProgressBar::new_spinner().with_message(what.to_string());
    if let Ok(style) = ProgressStyle::with_template("{spinner} {msg} [{elapsed}]") {
        spinner.set_style(style);
    }
    spinner.enable_steady_tick(Duration::from_millis(120));
    let start = Instant::now();
    let result = loop {
        match poll() {
            Ok(Some(value)) => break Ok(value),
            Ok(None) => {}
            Err(err) => break Err(err),
        }
        if start.elapsed() > timeout {
            break Err(anyhow::anyhow!(
                "gave up after {} minutes {what}",
                timeout.as_secs() / 60
            ));
        }
        thread::sleep(interval);
    };
    spinner.finish_and_clear();
    result
}

/// Retries `op` every five seconds for up to a minute while the service
/// answers with a client error, for resources that take a moment to become
/// usable (or releasable) after the call that changed them returned.
pub fn retry_while_settling<T>(mut op: impl FnMut() -> Result<T>) -> Result<T> {
    let start = Instant::now();
    loop {
        match op() {
            Ok(value) => return Ok(value),
            Err(err) => {
                let settling = matches!(ApiError::status_of(&err), Some(400 | 404 | 409));
                if !settling || start.elapsed() > Duration::from_secs(60) {
                    return Err(err);
                }
            }
        }
        thread::sleep(Duration::from_secs(5));
    }
}

/// Fails with `what` if a value that only a dry run may lack is missing.
pub fn need<'a, T>(value: Option<&'a T>, what: &str) -> Result<&'a T> {
    match value {
        Some(value) => Ok(value),
        None => bail!("internal error: no {what} to work with"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn describes_vpc_errors() {
        let body =
            r#"{"errors":[{"code":"not_found","message":"Instance not found"}],"trace":"x"}"#;
        let err = ApiError::new(
            &Method::GET,
            "https://h/v1/instances/x?version=1",
            404,
            body,
        );
        assert_eq!(err.code, "not_found");
        assert_eq!(
            err.to_string(),
            "GET https://h/v1/instances/x failed with HTTP 404 (not_found): Instance not found"
        );
    }

    #[test]
    fn describes_other_error_shapes() {
        let rc =
            r#"{"message":"Not authorized","status_code":403,"error_code":"RC-IamErrorResponse"}"#;
        assert_eq!(
            describe(rc),
            ("RC-IamErrorResponse".into(), "Not authorized".into())
        );
        let iam =
            r#"{"errorCode":"BXNIM0415E","errorMessage":"Provided API key could not be found."}"#;
        assert_eq!(describe(iam).0, "BXNIM0415E");
        let cos = "<?xml version=\"1.0\"?><Error><Code>BucketAlreadyOwnedByYou</Code><Message>yours</Message></Error>";
        assert_eq!(
            describe(cos),
            ("BucketAlreadyOwnedByYou".into(), "yours".into())
        );
        assert_eq!(
            describe("  gateway timeout "),
            (String::new(), "gateway timeout".into())
        );
    }

    #[test]
    fn finds_api_error_under_context() {
        let err = anyhow::Error::from(ApiError::new(&Method::GET, "u", 409, ""))
            .context("creating a thing")
            .context("doing it all");
        assert_eq!(ApiError::status_of(&err), Some(409));
        assert_eq!(ApiError::status_of(&anyhow::anyhow!("plain")), None);
    }
}
