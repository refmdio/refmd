//! The host functions the plugin uses (docs/plugins.md, section 2.4), behind a
//! trait so that synchronization can be tested natively.

use base64ct::{Base64, Encoding as _};
use refmd_plugin_sdk::host as sdk_host;
use serde::Deserialize;
use serde_json::Value;

use crate::GitError;

/// A document as `documents.list` describes it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct DocumentInfo {
    pub workspace: String,
    pub document: String,
    /// The document's folder, if the client reports folders.
    #[serde(default)]
    pub parent: Option<String>,
    /// The folder titles and the title, joined by `/`.
    pub path: String,
    pub title: String,
    #[serde(rename = "type", default)]
    pub kind: Option<String>,
}

/// A folder as `folders.list` describes it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct FolderInfo {
    pub workspace: String,
    pub folder: String,
    /// The folder titles, joined by `/`.
    pub path: String,
}

/// An HTTP request through `network.fetch`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpRequest {
    pub url: String,
    pub method: &'static str,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

/// An HTTP response.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// The first header named `name`, compared without regard to case.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// A Git-over-SSH command invocation through `network.ssh_exec`.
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

/// The result of `network.ssh_exec`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshExecResponse {
    pub stdout: Vec<u8>,
    pub stderr: String,
    pub exit_status: u32,
}

/// A freshly generated SSH keypair from `ssh.keygen`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SshKeygenResult {
    pub algorithm: String,
    pub private_key: String,
    pub public_key: String,
    pub fingerprint: String,
}

/// What the plugin asks of the client.
pub trait Host {
    fn documents(&mut self, workspace: Option<&str>) -> Result<Vec<DocumentInfo>, GitError>;
    fn document_text(&mut self, document: &str) -> Result<String, GitError>;
    /// The folders of a workspace, or `None` if the client does not provide
    /// folders.
    fn folders(&mut self, workspace: &str) -> Result<Option<Vec<FolderInfo>>, GitError>;
    /// Creates a folder in `parent`, or at the top of the workspace, and
    /// returns its identifier.
    fn create_folder(
        &mut self,
        workspace: &str,
        parent: Option<&str>,
        title: &str,
    ) -> Result<String, GitError>;
    /// Creates a document in `parent`, or at the top of the workspace, and
    /// returns its identifier.
    fn create_document(
        &mut self,
        workspace: &str,
        parent: Option<&str>,
        title: &str,
        text: &str,
    ) -> Result<String, GitError>;
    /// Replaces the bytes `start..end` of a document's text with `insert`.
    fn edit_document(
        &mut self,
        document: &str,
        start: usize,
        end: usize,
        insert: &str,
    ) -> Result<(), GitError>;
    fn data_get(&mut self, workspace: &str) -> Result<Value, GitError>;
    fn data_set(&mut self, workspace: &str, value: &Value) -> Result<(), GitError>;
    fn fetch(&mut self, request: &HttpRequest) -> Result<HttpResponse, GitError>;
    fn ssh_exec(&mut self, _request: &SshExecRequest) -> Result<SshExecResponse, GitError> {
        Err(GitError::Unsupported(
            "this client does not support Git over SSH".into(),
        ))
    }
    fn ssh_keygen(
        &mut self,
        _algorithm: &str,
        _comment: &str,
    ) -> Result<SshKeygenResult, GitError> {
        Err(GitError::Unsupported(
            "this client does not support SSH key generation".into(),
        ))
    }
    fn credential(&mut self, name: &str) -> Result<Option<String>, GitError>;
    fn set_credential(&mut self, name: &str, value: Option<&str>) -> Result<(), GitError>;
    fn notify(&mut self, title: &str, body: &str) -> Result<(), GitError>;
    /// The current time in seconds since the Unix epoch, if the client
    /// provides a clock.
    fn now(&mut self) -> Option<i64>;
    /// Local timezone offset east of UTC in minutes (default 0).
    fn time_offset_minutes(&mut self) -> i64 {
        0
    }
    /// Opens a document in the workspace editor, if supported.
    fn open_document(&mut self, _document: &str) -> Result<(), GitError> {
        Ok(())
    }
}

/// The client's host functions, called through the SDK.
pub struct ClientHost;

impl Host for ClientHost {
    fn documents(&mut self, workspace: Option<&str>) -> Result<Vec<DocumentInfo>, GitError> {
        let items = sdk_host::documents_list(workspace)?;
        Ok(items
            .into_iter()
            .map(|item| DocumentInfo {
                workspace: item.workspace,
                document: item.document,
                parent: item.parent,
                path: item.path,
                title: item.title,
                kind: (!item.kind.is_empty()).then_some(item.kind),
            })
            .collect())
    }

    fn document_text(&mut self, document: &str) -> Result<String, GitError> {
        Ok(sdk_host::document_get(document)?.text)
    }

    fn folders(&mut self, workspace: &str) -> Result<Option<Vec<FolderInfo>>, GitError> {
        match sdk_host::folders_list(Some(workspace)) {
            Ok(folders) => Ok(Some(
                folders
                    .into_iter()
                    .map(|folder| FolderInfo {
                        workspace: folder.workspace,
                        folder: folder.folder,
                        path: folder.path,
                    })
                    .collect(),
            )),
            Err(error) if error.code == "not_found" => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn create_folder(
        &mut self,
        workspace: &str,
        parent: Option<&str>,
        title: &str,
    ) -> Result<String, GitError> {
        Ok(sdk_host::folder_create(workspace, title, parent)?.folder)
    }

    fn create_document(
        &mut self,
        workspace: &str,
        parent: Option<&str>,
        title: &str,
        text: &str,
    ) -> Result<String, GitError> {
        let created = sdk_host::document_create(&sdk_host::CreateDocument {
            workspace: workspace.to_owned(),
            title: title.to_owned(),
            kind: None,
            parent: parent.map(str::to_owned),
            text: Some(text.to_owned()),
        })?;
        Ok(created.document)
    }

    fn edit_document(
        &mut self,
        document: &str,
        start: usize,
        end: usize,
        insert: &str,
    ) -> Result<(), GitError> {
        sdk_host::document_edit(&sdk_host::EditDocument::replace_range(
            document, start, end, insert,
        ))?;
        Ok(())
    }

    fn data_get(&mut self, workspace: &str) -> Result<Value, GitError> {
        Ok(
            sdk_host::data_get::<Value>(&sdk_host::DataPlace::Workspace(workspace.to_owned()))?
                .unwrap_or(Value::Null),
        )
    }

    fn data_set(&mut self, workspace: &str, value: &Value) -> Result<(), GitError> {
        sdk_host::data_set(&sdk_host::DataPlace::Workspace(workspace.to_owned()), value)?;
        Ok(())
    }

    fn fetch(&mut self, request: &HttpRequest) -> Result<HttpResponse, GitError> {
        let fetched = sdk_host::fetch(&sdk_host::FetchRequest {
            url: request.url.clone(),
            method: Some(request.method.to_owned()),
            headers: request.headers.iter().cloned().collect(),
            body: request
                .body
                .as_ref()
                .map(|body| Base64::encode_string(body)),
        })?;
        decode_response(fetched)
    }

    fn ssh_exec(&mut self, request: &SshExecRequest) -> Result<SshExecResponse, GitError> {
        let res = sdk_host::ssh_exec(&sdk_host::SshExecRequest {
            host: request.host.clone(),
            port: Some(request.port),
            username: Some(request.username.clone()),
            private_key: request.private_key.clone(),
            expected_host_fingerprint: request.expected_host_fingerprint.clone(),
            service: request.service.to_owned(),
            repo_path: request.repo_path.clone(),
            protocol_v2: request.protocol_v2,
            stdin: (!request.stdin.is_empty()).then(|| Base64::encode_string(&request.stdin)),
        })?;
        let stdout = if res.stdout.is_empty() {
            Vec::new()
        } else {
            Base64::decode_vec(&res.stdout)
                .map_err(|_| GitError::Host("invalid SSH stdout base64".into()))?
        };
        Ok(SshExecResponse {
            stdout,
            stderr: res.stderr,
            exit_status: res.exit_status,
        })
    }

    fn ssh_keygen(&mut self, algorithm: &str, comment: &str) -> Result<SshKeygenResult, GitError> {
        let res = sdk_host::ssh_keygen(&sdk_host::SshKeygenRequest {
            algorithm: Some(algorithm.to_owned()),
            comment: Some(comment.to_owned()),
        })?;
        Ok(SshKeygenResult {
            algorithm: res.algorithm,
            private_key: res.private_key,
            public_key: res.public_key,
            fingerprint: res.fingerprint,
        })
    }

    fn credential(&mut self, name: &str) -> Result<Option<String>, GitError> {
        Ok(sdk_host::credential_get(name)?)
    }

    fn set_credential(&mut self, name: &str, value: Option<&str>) -> Result<(), GitError> {
        sdk_host::credential_set(name, value)?;
        Ok(())
    }

    fn notify(&mut self, title: &str, body: &str) -> Result<(), GitError> {
        sdk_host::notify(title, body)?;
        Ok(())
    }

    fn now(&mut self) -> Option<i64> {
        let milliseconds = sdk_host::time_now().ok()? as i64;
        Some(milliseconds / 1000)
    }

    fn time_offset_minutes(&mut self) -> i64 {
        sdk_host::time_offset().unwrap_or(0)
    }

    fn open_document(&mut self, document: &str) -> Result<(), GitError> {
        sdk_host::workspace_open(&sdk_host::OpenTarget {
            document: Some(document.to_owned()),
            ..Default::default()
        })?;
        Ok(())
    }
}

/// Reads response headers given as an object or as a list of name and value
/// pairs.
fn decode_response(fetched: sdk_host::FetchResponse) -> Result<HttpResponse, GitError> {
    let headers = fetched.header_pairs();
    let body = match fetched.body {
        Some(body) => {
            Base64::decode_vec(&body).map_err(|_| GitError::Host("invalid response body".into()))?
        }
        None => Vec::new(),
    };
    Ok(HttpResponse {
        status: fetched.status,
        headers,
        body,
    })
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
    Some(
        refmd_plugin_sdk::days_from_civil(year, month, day) * 86_400
            + hour * 3_600
            + minute * 60
            + second,
    )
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

    #[test]
    fn responses_accept_header_objects_and_pairs() {
        let fetched: sdk_host::FetchResponse = serde_json::from_value(
            serde_json::json!({ "status": 200, "headers": { "Date": "x" }, "body": "aGk=" }),
        )
        .unwrap();
        let response = decode_response(fetched).unwrap();
        assert_eq!(response.body, b"hi");
        assert_eq!(response.header("date"), Some("x"));
        let fetched: sdk_host::FetchResponse = serde_json::from_value(
            serde_json::json!({ "status": 401, "headers": [["WWW-Authenticate", "Basic"]] }),
        )
        .unwrap();
        assert_eq!(
            decode_response(fetched).unwrap().header("www-authenticate"),
            Some("Basic")
        );
    }
}
