use super::{Result, ISSUER, RESOURCE};
use crate::Error::{self, *};
use serde::de::DeserializeOwned;
use serde_json::Value;
use std::{
    io::{Read, Write},
    time::Duration,
};
use zeroize::Zeroizing;

pub(super) const MAX_BODY: usize = 128 * 1024;
// Model entries can include instructions and capability metadata.
const MAX_CATALOG: usize = 2 * 1024 * 1024;

pub(super) struct Http {
    agent: ureq::Agent,
    reply_timeout: Duration,
    #[cfg(test)]
    pub(super) server: Option<String>,
}

pub(super) struct Stream {
    pub body: ureq::Body,
    pub request_id: String,
    /// The type the service named, as a fixed word for the journal.
    pub declared: &'static str,
}

// The service can return arbitrary text in errors and headers. Only write
// known codes and opaque request IDs to the journal.
fn request_id(response: &ureq::http::Response<ureq::Body>) -> String {
    response
        .headers()
        .get("x-request-id")
        .and_then(|v| v.to_str().ok())
        .filter(|s| {
            let id = s.strip_prefix("req_").unwrap_or(s);
            (8..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
        })
        .unwrap_or("-")
        .to_owned()
}

pub(super) fn failure(status: u16, error: &Value, request_id: &str) -> Error {
    let code = error
        .as_str()
        .or_else(|| error["code"].as_str())
        .unwrap_or_default();
    let result = match code {
        "invalid_grant"
        | "invalid_refresh_token"
        | "token_expired"
        | "refresh_token_expired"
        | "refresh_token_invalidated"
        | "refresh_token_reused" => SignInExpired,
        "subscription_sharing_usage_limit_exceeded" => Quota,
        "subscription_sharing_user_not_eligible" => PlanUnavailable,
        "chatpass_v2_scope_not_authorized" | "chatpass_v2_invalid_authorization_context" => {
            PermissionDenied
        }
        "subscription_sharing_invalid_user" => Authentication,
        "subscription_sharing_user_unavailable"
        | "subscription_sharing_usage_unavailable"
        | "subscription_sharing_unsupported_capability"
        | "subscription_sharing_route_not_supported"
        | "invalid_client"
        | "rate_limit_exceeded"
        | "server_error" => ChatgptUnavailable,
        _ => {
            return report(
                status,
                "-",
                request_id,
                match status {
                    401 => Authentication,
                    403 => PlanUnavailable,
                    _ => ChatgptUnavailable,
                },
            )
        }
    };
    report(status, code, request_id, result)
}

pub(super) fn report(status: u16, code: &str, request_id: &str, error: Error) -> Error {
    let _ = writeln!(
        std::io::stderr(),
        "workspace-chatgpt status={status} code={code} request_id={request_id}"
    );
    error
}

fn network(e: ureq::Error) -> Error {
    match e {
        ureq::Error::Timeout(_) => Timeout,
        ureq::Error::Io(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            ) =>
        {
            Timeout
        }
        _ => Offline,
    }
}

pub(super) fn read_error(e: std::io::Error) -> Error {
    if e.kind() == std::io::ErrorKind::InvalidData {
        MalformedOutput
    } else {
        network(e.into())
    }
}

fn read(response: ureq::http::Response<ureq::Body>) -> Result<Zeroizing<Vec<u8>>> {
    read_bounded(response, MAX_BODY)
}

fn read_bounded(
    response: ureq::http::Response<ureq::Body>,
    limit: usize,
) -> Result<Zeroizing<Vec<u8>>> {
    let status = response.status().as_u16();
    let id = request_id(&response);
    let mut bytes = Zeroizing::new(Vec::new());
    response
        .into_body()
        .into_reader()
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(read_error)?;
    if bytes.len() > limit {
        return Err(MalformedOutput);
    }
    if status != 200 {
        let body: Value = serde_json::from_slice(&bytes).unwrap_or_default();
        return Err(failure(status, &body["error"], &id));
    }
    Ok(bytes)
}

impl Http {
    pub(super) fn new() -> Self {
        let agent = ureq::Agent::new_with_config(
            ureq::Agent::config_builder()
                .proxy(None)
                .https_only(!cfg!(test))
                .max_redirects(0)
                .http_status_as_error(false)
                .timeout_connect(Some(Duration::from_secs(2)))
                .timeout_resolve(Some(Duration::from_secs(2)))
                .timeout_recv_response(Some(Duration::from_secs(10)))
                .timeout_per_read(Some(Duration::from_secs(5)))
                .timeout_global(Some(Duration::from_secs(15)))
                .build(),
        );
        Self {
            agent,
            reply_timeout: Duration::from_secs(25),
            #[cfg(test)]
            server: None,
        }
    }

    #[cfg(test)]
    pub(super) fn set_reply_timeout(&mut self, timeout: Duration) {
        self.reply_timeout = timeout;
    }

    fn url(&self, origin: &str, path: &str) -> String {
        #[cfg(test)]
        if let Some(server) = &self.server {
            return format!("{server}{path}");
        }
        format!("{origin}{path}")
    }

    pub(super) fn auth<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let bytes = read(
            self.agent
                .get(self.url(ISSUER, path))
                .call()
                .map_err(network)?,
        )?;
        serde_json::from_slice(&bytes).map_err(|_| MalformedOutput)
    }

    pub(super) fn form(&self, path: &str, fields: &[(&str, &str)]) -> Result<Zeroizing<Vec<u8>>> {
        let mut request = self.agent.post(self.url(ISSUER, path));
        if fields.contains(&("grant_type", "refresh_token")) {
            request = request
                .config()
                .timeout_global(Some(Duration::from_secs(3)))
                .build();
        }
        read(request.send_form(fields.iter().copied()).map_err(network)?)
    }

    pub(super) fn models(&self, token: &str) -> Result<Value> {
        let bytes = read_bounded(
            self.agent
                .get(self.url(RESOURCE, "/models"))
                .header("Authorization", format!("Bearer {token}"))
                .call()
                .map_err(network)?,
            MAX_CATALOG,
        )?;
        serde_json::from_slice(&bytes).map_err(|_| MalformedOutput)
    }

    pub(super) fn responses(&self, token: &str, request: &Value) -> Result<Stream> {
        let response = self
            .agent
            .post(self.url(RESOURCE, "/responses"))
            .config()
            .timeout_per_read(None)
            .timeout_recv_response(None)
            .timeout_global(Some(self.reply_timeout))
            .build()
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "application/json")
            .header("Accept", "text/event-stream")
            .send(request.to_string())
            .map_err(network)?;
        if response.status() != 200 {
            read(response)?;
            return Err(ChatgptUnavailable);
        }
        Ok(Stream {
            request_id: request_id(&response),
            declared: match response.body().mime_type() {
                None => "none",
                Some("text/event-stream") => "stream",
                Some("application/json") => "json",
                Some("text/html") => "html",
                Some("text/plain") => "text",
                Some(_) => "other",
            },
            body: response.into_body(),
        })
    }
}
