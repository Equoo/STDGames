//! HTTPS requests: Steam's web API and the cloud's file transfers.

use std::sync::OnceLock;
use std::time::Duration;

use ureq::Agent;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

use crate::Error;

const API: &str = "https://api.steampowered.com";

fn agent() -> &'static Agent {
    static AGENT: OnceLock<Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        // ureq is built without a crypto provider of its own.
        let _ = crate::tls_provider().install_default();
        Agent::config_builder()
            .tls_config(
                TlsConfig::builder()
                    .provider(TlsProvider::Rustls)
                    .root_certs(RootCerts::WebPki)
                    .build(),
            )
            .timeout_global(Some(Duration::from_secs(120)))
            .http_status_as_error(false)
            .build()
            .into()
    })
}

fn http_error(url: &str, e: impl std::fmt::Display) -> Error {
    Error::Http(format!("{url}: {e}"))
}

fn read(url: &str, mut resp: ureq::http::Response<ureq::Body>) -> Result<Vec<u8>, Error> {
    let status = resp.status();
    let body = resp
        .body_mut()
        .with_config()
        .limit(1 << 30)
        .read_to_vec()
        .map_err(|e| http_error(url, e))?;
    if !status.is_success() {
        let text = String::from_utf8_lossy(&body[..body.len().min(200)]).into_owned();
        return Err(http_error(url, format!("HTTP {status}: {text}")));
    }
    Ok(body)
}

pub(crate) fn get_json(url: &str) -> Result<serde_json::Value, Error> {
    let resp = agent().get(url).call().map_err(|e| http_error(url, e))?;
    serde_json::from_slice(&read(url, resp)?).map_err(|e| http_error(url, e))
}

/// GETs `url` with `headers`.
pub(crate) fn download(url: &str, headers: &[(String, String)]) -> Result<Vec<u8>, Error> {
    let mut req = agent().get(url);
    for (k, v) in headers {
        req = req.header(k, v);
    }
    let resp = req.call().map_err(|e| http_error(url, e))?;
    read(url, resp)
}

/// Sends `body` to `url` with `method` (PUT or POST).
pub(crate) fn upload(
    url: &str,
    method: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> Result<(), Error> {
    let mut req = if method == "POST" {
        agent().post(url)
    } else {
        agent().put(url)
    };
    for (k, v) in headers {
        req = req.header(k, v);
    }
    let resp = req.send(body).map_err(|e| http_error(url, e))?;
    read(url, resp).map(drop)
}

/// Calls a web API service method with `input` as its JSON request.
pub(crate) fn api(method: &str, input: &serde_json::Value) -> Result<serde_json::Value, Error> {
    let url = format!("{API}/{method}/v1/");
    let resp = agent()
        .post(&url)
        .send_form([("input_json", input.to_string())])
        .map_err(|e| http_error(&url, e))?;
    let result = resp
        .headers()
        .get("x-eresult")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    let body = read(&url, resp)?;
    if let Some(result) = result.filter(|r| *r != 1) {
        return Err(Error::Call {
            method: method.to_string(),
            result: crate::eresult_name(result),
        });
    }
    let value: serde_json::Value =
        serde_json::from_slice(&body).map_err(|e| http_error(&url, e))?;
    Ok(value["response"].clone())
}

/// Same as [`api`], as a GET with query parameters.
pub(crate) fn api_get(method: &str, query: &str) -> Result<serde_json::Value, Error> {
    let value = get_json(&format!("{API}/{method}/v1/?{query}"))?;
    Ok(value["response"].clone())
}
