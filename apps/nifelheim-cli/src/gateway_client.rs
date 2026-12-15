//! Client of a running `nifelheim serve --rest` (ADR 0014).
//!
//! The service holds the exclusive lock of the data directory, so a second `nifelheim` process
//! cannot open the core. It finds the gateway through `gateway.json` in the data directory,
//! reads the token from the file that names (mode 0600, never in a command line) and talks to
//! it over loopback. Only used when the gateway answers.

use std::{path::Path, time::Duration};

use nifelheim_api::{auth::Token, gateway};
use reqwest::{Method, StatusCode};
use serde_json::Value;

use crate::error::{CliError, EXIT_CANCELLED, EXIT_FAILURE, EXIT_INVALID_INPUT, EXIT_RESOURCES};

pub struct Gateway {
    client: reqwest::Client,
    base: String,
    token: Token,
}

fn unreachable_gateway() -> CliError {
    CliError::failure("gateway_unreachable", "the gateway does not answer")
}

impl Gateway {
    /// The gateway of `data_dir` if its file is there and it answers `GET /v1/health`.
    pub async fn discover(data_dir: &Path) -> Option<Self> {
        let info = gateway::read(data_dir)?;
        let token = Token::read(&data_dir.join(&info.token_file)).ok()?;
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(600))
            .connect_timeout(Duration::from_secs(2))
            .no_proxy()
            .build()
            .ok()?;
        let gw = Self {
            client,
            base: info.url,
            token,
        };
        gw.request(Method::GET, "/v1/health", None).await.ok()?;
        Some(gw)
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<reqwest::Response, CliError> {
        let mut req = self
            .client
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(self.token.secret());
        if let Some(b) = body {
            req = req.json(b);
        }
        req.send().await.map_err(|_| unreachable_gateway())
    }

    pub async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, CliError> {
        let resp = self.send(method, path, body).await?;
        let status = resp.status();
        let doc: Value = resp.json().await.map_err(|_| unreachable_gateway())?;
        if status.is_success() {
            Ok(doc)
        } else {
            Err(error_of(status, &doc))
        }
    }

    /// `POST` with a JSON body whose answer is a file: the bytes and the `X-Nifelheim-Job-Id`
    /// header. Errors come back as the unified error body.
    pub async fn post_for_bytes(
        &self,
        path: &str,
        body: &Value,
    ) -> Result<(Vec<u8>, Option<String>), CliError> {
        let resp = self.send(Method::POST, path, Some(body)).await?;
        let status = resp.status();
        if status.is_success() {
            let job = resp
                .headers()
                .get("x-nifelheim-job-id")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            let bytes = resp.bytes().await.map_err(|_| unreachable_gateway())?;
            return Ok((bytes.to_vec(), job));
        }
        let doc: Value = resp.json().await.map_err(|_| unreachable_gateway())?;
        Err(error_of(status, &doc))
    }

    pub async fn bytes(&self, path: &str) -> Result<Vec<u8>, CliError> {
        let resp = self.send(Method::GET, path, None).await?;
        let status = resp.status();
        if status.is_success() {
            return resp
                .bytes()
                .await
                .map(|b| b.to_vec())
                .map_err(|_| unreachable_gateway());
        }
        let doc: Value = resp.json().await.map_err(|_| unreachable_gateway())?;
        Err(error_of(status, &doc))
    }
}

/// The unified error body as a CLI error with the exit code of its class.
fn error_of(status: StatusCode, doc: &Value) -> CliError {
    let e = &doc["error"];
    let exit = match e["class"].as_str() {
        Some("InvalidInput" | "UnsupportedCapability") => EXIT_INVALID_INPUT,
        Some("ResourceExhausted") => EXIT_RESOURCES,
        Some("Cancelled") => EXIT_CANCELLED,
        _ => EXIT_FAILURE,
    };
    let code = e["code"].as_str().unwrap_or("gateway_error");
    let message = e["message"]
        .as_str()
        .map_or_else(|| format!("gateway answered {status}"), str::to_owned);
    let err = CliError::new(exit, code, message);
    match e["job_id"].as_str() {
        Some(id) => err.with_job(id),
        None => err,
    }
}
