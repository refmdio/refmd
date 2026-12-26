//! Host interface for RefMD's built-in Git synchronization feature,
//! abstracting workspace storage and network/SSH transport across Desktop,
//! Web, and native unit tests.

use base64ct::{Base64, Encoding as _};
use futures::future::LocalBoxFuture;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::GitError;

/// A workspace document summary.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct DocumentInfo {
    pub workspace: String,
    pub document: String,
    #[serde(default)]
    pub parent: Option<String>,
    /// The folder titles and document title, joined by `/`.
    pub path: String,
    pub title: String,
    #[serde(rename = "type", default)]
    pub kind: Option<String>,
}

/// A workspace folder summary.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct FolderInfo {
    pub workspace: String,
    pub folder: String,
    #[serde(default)]
    pub parent: Option<String>,
    pub path: String,
    #[serde(default)]
    pub title: String,
}

/// An HTTPS request to a Git remote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpRequest {
    pub url: String,
    pub method: &'static str,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

impl HttpRequest {
    /// Encodes this request into the JSON RPC envelope expected by the web Git transport worker.
    pub fn to_rpc_json(&self) -> Value {
        let headers: Map<String, Value> = self
            .headers
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();
        json!({
            "url": self.url,
            "method": self.method,
            "headers": headers,
            "body": self.body.as_ref().map(|b| Base64::encode_string(b)),
        })
    }
}

/// An HTTPS response from a Git remote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// The first header named `name`, compared ASCII case-insensitively.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }

    /// Decodes a JSON RPC response returned by the web Git transport worker.
    pub fn from_rpc_json(value: &Value) -> Result<Self, GitError> {
        let status = value["status"].as_u64().unwrap_or(0) as u16;
        let mut headers = Vec::new();
        if let Some(obj) = value["headers"].as_object() {
            for (k, v) in obj {
                if let Some(s) = v.as_str() {
                    headers.push((k.clone(), s.to_owned()));
                }
            }
        } else if let Some(arr) = value["headers"].as_array() {
            for pair in arr {
                if let (Some(k), Some(v)) = (pair[0].as_str(), pair[1].as_str()) {
                    headers.push((k.to_owned(), v.to_owned()));
                }
            }
        }
        let body = match value["body"].as_str() {
            Some(b64) if !b64.is_empty() => Base64::decode_vec(b64)
                .map_err(|_| GitError::Host("invalid response body base64".into()))?,
            _ => Vec::new(),
        };
        Ok(Self {
            status,
            headers,
            body,
        })
    }
}

/// A Git-over-SSH command invocation (`git-upload-pack` or `git-receive-pack`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshExecRequest {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub private_key: String,
    pub expected_host_fingerprint: Option<String>,
    pub service: &'static str,
    pub repo_path: String,
    pub protocol_v2: bool,
    pub stdin: Vec<u8>,
}

impl SshExecRequest {
    /// Encodes this SSH command request into the JSON RPC envelope expected by the transport worker.
    pub fn to_rpc_json(&self) -> Value {
        json!({
            "host": self.host,
            "port": self.port,
            "username": self.username,
            "private_key": self.private_key,
            "expected_host_fingerprint": self.expected_host_fingerprint,
            "service": self.service,
            "repo_path": self.repo_path,
            "protocol_v2": self.protocol_v2,
            "stdin": (!self.stdin.is_empty()).then(|| Base64::encode_string(&self.stdin)),
        })
    }
}

/// The result of a Git-over-SSH command invocation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshExecResponse {
    pub stdout: Vec<u8>,
    pub stderr: String,
    pub exit_status: u32,
}

impl SshExecResponse {
    /// Decodes a JSON RPC `ssh_exec` response returned by the transport worker.
    pub fn from_rpc_json(value: &Value) -> Result<Self, GitError> {
        let stdout = match value["stdout"].as_str() {
            Some(b64) if !b64.is_empty() => Base64::decode_vec(b64)
                .map_err(|_| GitError::Host("invalid SSH stdout base64".into()))?,
            _ => Vec::new(),
        };
        Ok(Self {
            stdout,
            stderr: value["stderr"].as_str().unwrap_or_default().to_owned(),
            exit_status: value["exit_status"].as_u64().unwrap_or(0) as u32,
        })
    }
}

/// A freshly generated SSH keypair.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshKeygenResult {
    pub algorithm: String,
    pub private_key: String,
    pub public_key: String,
    pub fingerprint: String,
}

impl SshKeygenResult {
    /// Builds the JSON RPC `ssh_keygen` request envelope.
    pub fn request_json(algorithm: &str, comment: &str) -> Value {
        json!({
            "algorithm": algorithm,
            "comment": comment,
        })
    }

    /// Decodes a JSON RPC `ssh_keygen` response object.
    pub fn from_rpc_json(value: &Value) -> Self {
        Self {
            algorithm: value["algorithm"].as_str().unwrap_or_default().to_owned(),
            private_key: value["private_key"].as_str().unwrap_or_default().to_owned(),
            public_key: value["public_key"].as_str().unwrap_or_default().to_owned(),
            fingerprint: value["fingerprint"].as_str().unwrap_or_default().to_owned(),
        }
    }
}

pub type HostFuture<'a, T> = LocalBoxFuture<'a, Result<T, GitError>>;

/// Asynchronous host operations required by [`crate::sync_workspace`].
pub trait Host {
    fn documents<'a>(&'a mut self, workspace: Option<&'a str>)
    -> HostFuture<'a, Vec<DocumentInfo>>;
    fn document_text<'a>(&'a mut self, document: &'a str) -> HostFuture<'a, String>;
    fn folders<'a>(&'a mut self, workspace: &'a str) -> HostFuture<'a, Option<Vec<FolderInfo>>>;
    fn create_folder<'a>(
        &'a mut self,
        workspace: &'a str,
        parent: Option<&'a str>,
        title: &'a str,
    ) -> HostFuture<'a, String>;
    fn create_document<'a>(
        &'a mut self,
        workspace: &'a str,
        parent: Option<&'a str>,
        title: &'a str,
        text: &'a str,
    ) -> HostFuture<'a, String>;
    fn edit_document<'a>(
        &'a mut self,
        document: &'a str,
        start: usize,
        end: usize,
        insert: &'a str,
    ) -> HostFuture<'a, ()>;
    fn data_get<'a>(&'a mut self, workspace: &'a str) -> HostFuture<'a, Value>;
    fn data_set<'a>(&'a mut self, workspace: &'a str, value: &'a Value) -> HostFuture<'a, ()>;
    fn fetch<'a>(&'a mut self, request: &'a HttpRequest) -> HostFuture<'a, HttpResponse>;
    fn ssh_exec<'a>(&'a mut self, _request: &'a SshExecRequest) -> HostFuture<'a, SshExecResponse> {
        Box::pin(async {
            Err(GitError::Unsupported(
                "this client does not support Git over SSH".into(),
            ))
        })
    }
    fn ssh_keygen<'a>(
        &'a mut self,
        _algorithm: &'a str,
        _comment: &'a str,
    ) -> HostFuture<'a, SshKeygenResult> {
        Box::pin(async {
            Err(GitError::Unsupported(
                "this client does not support SSH key generation".into(),
            ))
        })
    }
    fn credential<'a>(&'a mut self, name: &'a str) -> HostFuture<'a, Option<String>>;
    fn set_credential<'a>(
        &'a mut self,
        name: &'a str,
        value: Option<&'a str>,
    ) -> HostFuture<'a, ()>;
    fn notify<'a>(&'a mut self, title: &'a str, body: &'a str) -> HostFuture<'a, ()>;
    /// The current time in seconds since the Unix epoch.
    fn now(&mut self) -> Option<i64>;
    /// Local timezone offset east of UTC in minutes (default 0).
    fn time_offset_minutes(&mut self) -> i64 {
        0
    }
}

/// Parses an HTTP date (RFC 9110, IMF-fixdate), such as
/// `Sun, 06 Nov 1994 08:49:37 GMT`, into seconds since the Unix epoch.
pub fn parse_http_date(text: &str) -> Option<i64> {
    let parts: Vec<&str> = text.split_whitespace().collect();
    let [_, day, month, year, time, "GMT"] = parts.as_slice() else {
        return None;
    };
    let day: u32 = day.parse().ok()?;
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .iter()
    .position(|name| name == month)? as u32
        + 1;
    let year: i64 = year.parse().ok()?;
    let clock: Vec<i64> = time
        .split(':')
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    let [hour, minute, second] = clock.as_slice() else {
        return None;
    };
    Some(days_from_civil(year, month, day) * 86_400 + hour * 3_600 + minute * 60 + second)
}

/// Howard Hinnant's civil-date algorithm: days since 1970-01-01.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400) as u64;
    let m = u64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + u64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_dates_parse() {
        assert_eq!(
            parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(784_111_777)
        );
        assert_eq!(parse_http_date("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        assert_eq!(
            parse_http_date("Fri, 04 Dec 2026 14:50:38 GMT"),
            Some(1_796_395_838)
        );
        assert_eq!(parse_http_date("yesterday"), None);
    }
}
