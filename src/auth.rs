// SPDX-License-Identifier: MIT

//! IAM bearer tokens: from an API key, or borrowed from the `ibmcloud` CLI's
//! login session.

use std::cell::RefCell;
use std::env;
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use reqwest::Method;
use reqwest::blocking::Client;
use reqwest::header::ACCEPT;
use serde_json::Value;

use crate::api::ApiError;
use crate::config;

const TOKEN_URL: &str = "https://iam.cloud.ibm.com/identity/token";
pub const API_KEY_VAR: &str = "IBMCLOUD_API_KEY";

/// Tokens are replaced once they have less than this many seconds left.
const REFRESH_MARGIN: u64 = 300;

enum Source {
    /// An API key, and where it was found.
    ApiKey {
        key: String,
        origin: String,
    },
    Cli,
}

struct Token {
    value: String,
    expires: u64,
    fetched: Instant,
}

pub struct Auth {
    http: Client,
    source: Source,
    token: RefCell<Option<Token>>,
}

impl Auth {
    /// Uses the API key in `IBMCLOUD_API_KEY`, else the one in the settings
    /// on file, else the CLI's session.
    pub fn from_env(http: Client) -> Result<Self> {
        let env_key = env::var(API_KEY_VAR).ok();
        let source = match choose_key(env_key.as_deref(), config::load()?.api_key()) {
            Some((key, true)) => Source::ApiKey {
                key,
                origin: format!("${API_KEY_VAR}"),
            },
            Some((key, false)) => Source::ApiKey {
                key,
                origin: config::path()?.display().to_string(),
            },
            None => Source::Cli,
        };
        Ok(Self {
            http,
            source,
            token: RefCell::new(None),
        })
    }

    pub fn bearer(&self) -> Result<String> {
        let now = unix_now();
        if let Some(token) = self.token.borrow().as_ref() {
            let fresh = now + REFRESH_MARGIN < token.expires;
            // A CLI session near its end can keep handing back the same
            // token; don't shell out again for every request.
            let just_fetched =
                now < token.expires && token.fetched.elapsed() < Duration::from_secs(30);
            if fresh || just_fetched {
                return Ok(token.value.clone());
            }
        }

        let value = match &self.source {
            Source::ApiKey { key, origin } => self
                .exchange(key)
                .with_context(|| format!("exchanging the API key from {origin} for a token"))?,
            Source::Cli => cli_token()?,
        };
        let expires = claims(&value)?
            .get("exp")
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow!("the IAM token has no expiry"))?;
        if expires <= now {
            bail!(
                "the IBM Cloud session has expired; run `ibmcloud login` again, \
                 or give devclown an API key (`devclown config`, or {API_KEY_VAR})"
            );
        }
        *self.token.borrow_mut() = Some(Token {
            value: value.clone(),
            expires,
            fetched: Instant::now(),
        });
        Ok(value)
    }

    pub fn account_id(&self) -> Result<String> {
        account_of(&claims(&self.bearer()?)?)
    }

    fn exchange(&self, key: &str) -> Result<String> {
        let response = self
            .http
            .post(TOKEN_URL)
            .header(ACCEPT, "application/json")
            .form(&[
                ("grant_type", "urn:ibm:params:oauth:grant-type:apikey"),
                ("apikey", key),
            ])
            .send()
            .context("requesting an IAM token")?;
        let status = response.status();
        let body = response.text().context("requesting an IAM token")?;
        if !status.is_success() {
            let err = ApiError::new(&Method::POST, TOKEN_URL, status.as_u16(), &body);
            return Err(err.into());
        }
        let body: Value = serde_json::from_str(&body).context("decoding the IAM token response")?;
        match body.get("access_token").and_then(Value::as_str) {
            Some(token) => Ok(token.to_string()),
            None => bail!("the IAM token response has no access_token"),
        }
    }
}

/// Which API key to use, if any, and whether it is the environment's: that
/// one comes before the one on file.
fn choose_key(env: Option<&str>, file: Option<&str>) -> Option<(String, bool)> {
    let filled = |key: Option<&str>| {
        key.map(str::trim)
            .filter(|key| !key.is_empty())
            .map(str::to_string)
    };
    filled(env)
        .map(|key| (key, true))
        .or_else(|| filled(file).map(|key| (key, false)))
}

fn cli_token() -> Result<String> {
    let output = Command::new("ibmcloud")
        .args(["iam", "oauth-tokens", "--output", "json"])
        .output()
        .map_err(|err| {
            anyhow!(
                "there is no API key and the `ibmcloud` CLI could not be run ({err}); \
                 give devclown a key (`devclown config`, or {API_KEY_VAR}), \
                 or install the CLI and run `ibmcloud login`"
            )
        })?;
    if !output.status.success() {
        bail!(
            "`ibmcloud iam oauth-tokens` failed; are you logged in (`ibmcloud login`)?\n{}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let body: Value = serde_json::from_slice(&output.stdout)
        .context("unexpected output from `ibmcloud iam oauth-tokens`")?;
    let token = body
        .get("iam_token")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let token = token.strip_prefix("Bearer ").unwrap_or(token).trim();
    if token.is_empty() {
        bail!(
            "not logged in to IBM Cloud; run `ibmcloud login`, \
             or give devclown an API key (`devclown config`, or {API_KEY_VAR})"
        );
    }
    Ok(token.to_string())
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// The claims of a JWT. The signature is not checked: the token is only
/// read for its expiry and account, and IBM validates it on every request.
fn claims(token: &str) -> Result<Value> {
    let payload = token
        .split('.')
        .nth(1)
        .ok_or_else(|| anyhow!("malformed IAM token"))?;
    let bytes = URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .context("malformed IAM token")?;
    serde_json::from_slice(&bytes).context("malformed IAM token")
}

fn account_of(claims: &Value) -> Result<String> {
    claims
        .pointer("/account/bss")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            anyhow!("the IAM token names no account; select one with `ibmcloud target -c`")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jwt(payload: &str) -> String {
        format!("e30.{}.sig", URL_SAFE_NO_PAD.encode(payload))
    }

    #[test]
    fn prefers_the_key_in_the_environment() {
        let key = |text: &str, env: bool| Some((text.to_string(), env));
        assert_eq!(
            choose_key(Some("from-env"), Some("on-file")),
            key("from-env", true)
        );
        assert_eq!(choose_key(Some(" from-env\n"), None), key("from-env", true));
        assert_eq!(choose_key(None, Some("on-file")), key("on-file", false));
        assert_eq!(
            choose_key(Some("  "), Some("on-file")),
            key("on-file", false)
        );
        assert_eq!(choose_key(None, None), None);
        assert_eq!(choose_key(Some(""), Some(" ")), None);
    }

    #[test]
    fn reads_account_and_expiry() {
        let token = jwt(r#"{"account":{"bss":"a2b2","valid":true},"exp":1796400000}"#);
        let claims = claims(&token).unwrap();
        assert_eq!(account_of(&claims).unwrap(), "a2b2");
        assert_eq!(claims["exp"], 1796400000u64);
    }

    #[test]
    fn rejects_tokens_without_account() {
        assert!(account_of(&claims(&jwt(r#"{"exp":1}"#)).unwrap()).is_err());
        assert!(claims("not-a-jwt").is_err());
    }
}
