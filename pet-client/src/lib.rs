//! Dependency-light client for the local pet alert API.

use pet_alert::AlertRequest;
use pet_core::{Action, DEFAULT_LISTEN_ADDR};
use serde_json::Value;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("invalid pet URL: {0}")]
    InvalidUrl(String),
    #[error("network error: {0}")]
    Io(#[from] std::io::Error),
    #[error("invalid HTTP response: {0}")]
    Protocol(String),
    #[error("HTTP {status}: {body}")]
    Http { status: u16, body: String },
    #[error("invalid JSON response: {0}")]
    Json(#[from] serde_json::Error),
}

#[derive(Debug, Clone)]
pub struct Client {
    base: String,
    token: Option<String>,
}

impl Client {
    pub fn new(base: impl Into<String>) -> Self {
        Self {
            base: base.into().trim_end_matches('/').to_owned(),
            token: None,
        }
    }

    pub fn default_local() -> Self {
        Self::from_options(None, None)
    }

    /// Resolve each CLI override independently, then normalize the target.
    pub fn from_options(base: Option<String>, token: Option<String>) -> Self {
        let base = base
            .or_else(|| std::env::var("PET_URL").ok())
            .unwrap_or_else(|| format!("http://{DEFAULT_LISTEN_ADDR}"));
        let token = token.or_else(|| std::env::var("PET_API_TOKEN").ok());
        Self::new(base).with_token(token.unwrap_or_default())
    }

    pub fn with_token(mut self, token: impl Into<String>) -> Self {
        let token = token.into();
        self.token = if token.is_empty() { None } else { Some(token) };
        self
    }

    pub fn base_url(&self) -> &str {
        &self.base
    }

    pub fn health(&self) -> Result<Value, ClientError> {
        self.get("/health")
    }

    pub fn state(&self) -> Result<Value, ClientError> {
        self.get("/v1/state")
    }

    pub fn history(&self) -> Result<Value, ClientError> {
        self.get("/v1/alerts/history")
    }

    pub fn alert(&self, request: &AlertRequest) -> Result<Value, ClientError> {
        let body = serde_json::to_vec(request)?;
        self.request("POST", "/v1/alerts", Some("application/json"), &body)
    }

    pub fn alert_text(&self, text: impl Into<String>) -> Result<Value, ClientError> {
        let request = AlertRequest {
            body: text.into(),
            ..AlertRequest::default()
        };
        self.alert(&request)
    }

    pub fn dismiss(&self, id: &str) -> Result<Value, ClientError> {
        self.request("DELETE", &format!("/v1/alerts/{id}"), None, &[])
    }

    pub fn dismiss_oldest(&self) -> Result<Value, ClientError> {
        self.request("POST", "/v1/alerts/dismiss", None, &[])
    }

    pub fn clear(&self) -> Result<Value, ClientError> {
        self.request("DELETE", "/v1/alerts", None, &[])
    }

    pub fn interact(&self, action: Action) -> Result<Value, ClientError> {
        self.request("POST", &format!("/v1/interact/{action}"), None, &[])
    }

    pub fn get(&self, path: &str) -> Result<Value, ClientError> {
        self.request("GET", path, None, &[])
    }

    fn request(
        &self,
        method: &str,
        path: &str,
        content_type: Option<&str>,
        body: &[u8],
    ) -> Result<Value, ClientError> {
        let (host, port, base_path) = parse_http_url(&self.base)?;
        let full_path = format!("{base_path}{path}");
        let address = (host.as_str(), port)
            .to_socket_addrs()?
            .next()
            .ok_or_else(|| ClientError::InvalidUrl(self.base.clone()))?;
        let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(3))?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;

        let auth = self
            .token
            .as_deref()
            .map(|token| format!("Authorization: Bearer {token}\r\n"))
            .unwrap_or_default();
        let content_type = content_type
            .map(|value| format!("Content-Type: {value}\r\n"))
            .unwrap_or_default();
        write!(
            stream,
            "{method} {full_path} HTTP/1.1\r\nHost: {host}:{port}\r\n{auth}{content_type}Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )?;
        stream.write_all(body)?;
        stream.flush()?;

        let mut response = Vec::new();
        stream.read_to_end(&mut response)?;
        let split = response
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .ok_or_else(|| ClientError::Protocol("missing header terminator".into()))?;
        let headers = String::from_utf8_lossy(&response[..split]);
        let mut lines = headers.lines();
        let status_line = lines
            .next()
            .ok_or_else(|| ClientError::Protocol("missing status line".into()))?;
        let status = status_line
            .split_whitespace()
            .nth(1)
            .ok_or_else(|| ClientError::Protocol(format!("bad status line: {status_line}")))?
            .parse::<u16>()
            .map_err(|_| ClientError::Protocol(format!("bad status line: {status_line}")))?;
        let body_start = split + 4;
        let mut content_length = None;
        let mut chunked = false;
        for line in lines {
            if let Some((name, value)) = line.split_once(':') {
                let name = name.trim().to_ascii_lowercase();
                let value = value.trim();
                if name == "content-length" {
                    content_length = value.parse::<usize>().ok();
                } else if name == "transfer-encoding"
                    && value.to_ascii_lowercase().contains("chunked")
                {
                    chunked = true;
                }
            }
        }
        let payload = &response[body_start..];
        let payload = if chunked {
            decode_chunked(payload)?
        } else if let Some(length) = content_length {
            if payload.len() < length {
                return Err(ClientError::Protocol("truncated response body".into()));
            }
            payload[..length].to_vec()
        } else {
            payload.to_vec()
        };

        let text = String::from_utf8_lossy(&payload).into_owned();
        if !(200..300).contains(&status) {
            return Err(ClientError::Http { status, body: text });
        }
        if text.trim().is_empty() {
            return Ok(Value::Null);
        }
        Ok(serde_json::from_str(&text)?)
    }
}

fn parse_http_url(url: &str) -> Result<(String, u16, String), ClientError> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| ClientError::InvalidUrl(url.to_owned()))?;
    let (authority, path) = match rest.split_once('/') {
        Some((authority, path)) => (authority, format!("/{path}")),
        None => (rest, String::new()),
    };
    if authority.is_empty() {
        return Err(ClientError::InvalidUrl(url.to_owned()));
    }
    let (host, port) = if let Some((host, port)) = authority.rsplit_once(':') {
        let port = port
            .parse::<u16>()
            .map_err(|_| ClientError::InvalidUrl(url.to_owned()))?;
        (host.trim_matches(['[', ']']).to_owned(), port)
    } else {
        (authority.to_owned(), 80)
    };
    Ok((host, port, path))
}

fn decode_chunked(input: &[u8]) -> Result<Vec<u8>, ClientError> {
    let mut output = Vec::new();
    let mut rest = input;
    while let Some(line_end) = rest.windows(2).position(|w| w == b"\r\n") {
        let size_text = String::from_utf8_lossy(&rest[..line_end]);
        let size_text = size_text.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_text, 16)
            .map_err(|_| ClientError::Protocol("invalid chunk size".into()))?;
        rest = &rest[line_end + 2..];
        if size == 0 {
            break;
        }
        if rest.len() < size + 2 {
            return Err(ClientError::Protocol("truncated chunk".into()));
        }
        output.extend_from_slice(&rest[..size]);
        rest = &rest[size + 2..];
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pet_core::{unix_millis, Pet};
    use pet_server::{spawn, ServerOptions, Service};
    use std::sync::Arc;

    #[test]
    fn client_roundtrips_with_server() {
        let service = Arc::new(Service::new(Pet::new("Test", unix_millis())));
        let handle = spawn(
            Arc::clone(&service),
            "127.0.0.1:0",
            ServerOptions {
                token: None,
                cors: false,
            },
        )
        .unwrap();
        let client = Client::new(handle.url());
        assert_eq!(client.health().unwrap()["ok"], true);
        let created = client.alert_text("hello").unwrap();
        let id = created["alert"]["id"].as_str().unwrap().to_owned();
        assert_eq!(client.state().unwrap()["alerts"][0]["body"], "hello");
        client.dismiss(&id).unwrap();
        assert_eq!(
            client.state().unwrap()["alerts"].as_array().unwrap().len(),
            0
        );
        assert!(
            client.interact(Action::Cuddle).unwrap()["pet"]["xp"]
                .as_u64()
                .unwrap()
                >= 2
        );
    }
}
