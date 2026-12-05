//! Minimal JSON-RPC client with bounded retries on transport failures.
//! Every call that reaches here is safe to repeat: reads are idempotent and
//! raw-transaction broadcasts resend the same signed bytes.

use anyhow::{Result, anyhow};
use serde_json::{Value, json};
use std::time::Duration;

#[derive(Debug)]
pub enum RpcError {
    /// Connection dropped, timeout, HTTP 5xx: the request may or may not have taken effect.
    Transport(String),
    /// The node answered with a JSON-RPC error object.
    Node { code: i64, message: String },
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RpcError::Transport(s) => write!(f, "transport: {s}"),
            RpcError::Node { code, message } => write!(f, "node error {code}: {message}"),
        }
    }
}

#[derive(Clone)]
pub struct Rpc {
    url: String,
    http: reqwest::Client,
}

impl Rpc {
    pub fn new(url: &str) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(3))
            .pool_max_idle_per_host(0)
            .build()
            .expect("http client");
        Rpc { url: url.to_string(), http }
    }

    /// One attempt, no retry.
    pub async fn call_once(&self, method: &str, params: Value) -> std::result::Result<Value, RpcError> {
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let resp = self
            .http
            .post(&self.url)
            .json(&body)
            .send()
            .await
            .map_err(|e| RpcError::Transport(e.to_string()))?;
        if resp.status().is_server_error() {
            return Err(RpcError::Transport(format!("http {}", resp.status())));
        }
        let v: Value = resp.json().await.map_err(|e| RpcError::Transport(e.to_string()))?;
        if let Some(err) = v.get("error") {
            return Err(RpcError::Node {
                code: err.get("code").and_then(|c| c.as_i64()).unwrap_or(0),
                message: err.get("message").and_then(|m| m.as_str()).unwrap_or("").to_string(),
            });
        }
        Ok(v.get("result").cloned().unwrap_or(Value::Null))
    }

    /// Retries transport failures with exponential backoff; node errors are returned as-is.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value> {
        let mut delay = Duration::from_millis(50);
        for attempt in 0..10 {
            match self.call_once(method, params.clone()).await {
                Ok(v) => return Ok(v),
                Err(RpcError::Transport(e)) => {
                    tracing::warn!(method, attempt, error = %e, "rpc transport failure, retrying");
                    tokio::time::sleep(delay).await;
                    delay = (delay * 2).min(Duration::from_secs(1));
                }
                Err(e @ RpcError::Node { .. }) => return Err(anyhow!("{e}")),
            }
        }
        Err(anyhow!("rpc {method}: retries exhausted"))
    }
}

pub fn hex_u64(v: &Value) -> Result<u64> {
    let s = v.as_str().ok_or_else(|| anyhow!("expected hex string, got {v}"))?;
    Ok(u64::from_str_radix(s.trim_start_matches("0x"), 16)?)
}
