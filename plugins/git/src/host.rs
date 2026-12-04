//! The host functions the plugin uses (docs/plugins.md, section 2.4), behind a
//! trait so that synchronization can be tested natively.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use serde_json::{Value, json};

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
    fn credential(&mut self, name: &str) -> Result<Option<String>, GitError>;
    fn set_credential(&mut self, name: &str, value: Option<&str>) -> Result<(), GitError>;
    fn notify(&mut self, title: &str, body: &str) -> Result<(), GitError>;
    /// The current time in seconds since the Unix epoch, if the client
    /// provides a clock.
    fn now(&mut self) -> Option<i64>;
}

/// The client's host functions, called through the SDK.
pub struct ClientHost;

#[derive(Deserialize)]
struct Fetched {
    status: u16,
    #[serde(default)]
    headers: Value,
    #[serde(default)]
    body: Option<String>,
}

#[derive(Deserialize)]
struct Created {
    document: String,
}

#[derive(Deserialize)]
struct CreatedFolder {
    folder: String,
}

#[derive(Deserialize)]
struct Got {
    text: String,
}

impl Host for ClientHost {
    fn documents(&mut self, workspace: Option<&str>) -> Result<Vec<DocumentInfo>, GitError> {
        let params = match workspace {
            Some(workspace) => json!({ "workspace": workspace }),
            None => json!({}),
        };
        Ok(refmd_plugin_sdk::call("documents.list", &params)?)
    }

    fn document_text(&mut self, document: &str) -> Result<String, GitError> {
        let got: Got = refmd_plugin_sdk::call("document.get", &json!({ "document": document }))?;
        Ok(got.text)
    }

    fn folders(&mut self, workspace: &str) -> Result<Option<Vec<FolderInfo>>, GitError> {
        match refmd_plugin_sdk::call("folders.list", &json!({ "workspace": workspace })) {
            Ok(folders) => Ok(Some(folders)),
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
        let created: CreatedFolder = refmd_plugin_sdk::call(
            "folder.create",
            &json!({ "workspace": workspace, "parent": parent, "title": title }),
        )?;
        Ok(created.folder)
    }

    fn create_document(
        &mut self,
        workspace: &str,
        parent: Option<&str>,
        title: &str,
        text: &str,
    ) -> Result<String, GitError> {
        let mut params = json!({ "workspace": workspace, "title": title, "text": text });
        if let Some(parent) = parent {
            params["parent"] = Value::String(parent.to_owned());
        }
        let created: Created = refmd_plugin_sdk::call("document.create", &params)?;
        Ok(created.document)
    }

    fn edit_document(
        &mut self,
        document: &str,
        start: usize,
        end: usize,
        insert: &str,
    ) -> Result<(), GitError> {
        let _: Value = refmd_plugin_sdk::call(
            "document.edit",
            &json!({ "document": document, "start": start, "end": end, "insert": insert }),
        )?;
        Ok(())
    }

    fn data_get(&mut self, workspace: &str) -> Result<Value, GitError> {
        Ok(refmd_plugin_sdk::call(
            "data.get",
            &json!({ "place": { "workspace": workspace } }),
        )?)
    }

    fn data_set(&mut self, workspace: &str, value: &Value) -> Result<(), GitError> {
        let _: Value = refmd_plugin_sdk::call(
            "data.set",
            &json!({ "place": { "workspace": workspace }, "value": value }),
        )?;
        Ok(())
    }

    fn fetch(&mut self, request: &HttpRequest) -> Result<HttpResponse, GitError> {
        let headers: serde_json::Map<String, Value> = request
            .headers
            .iter()
            .map(|(name, value)| (name.clone(), Value::String(value.clone())))
            .collect();
        let mut params =
            json!({ "url": request.url, "method": request.method, "headers": headers });
        if let Some(body) = &request.body {
            params["body"] = Value::String(STANDARD.encode(body));
        }
        let fetched: Fetched = refmd_plugin_sdk::call("network.fetch", &params)?;
        decode_response(fetched)
    }

    fn credential(&mut self, name: &str) -> Result<Option<String>, GitError> {
        Ok(refmd_plugin_sdk::call(
            "credentials.get",
            &json!({ "name": name }),
        )?)
    }

    fn set_credential(&mut self, name: &str, value: Option<&str>) -> Result<(), GitError> {
        let _: Value =
            refmd_plugin_sdk::call("credentials.set", &json!({ "name": name, "value": value }))?;
        Ok(())
    }

    fn notify(&mut self, title: &str, body: &str) -> Result<(), GitError> {
        let _: Value = refmd_plugin_sdk::call("notify", &json!({ "title": title, "body": body }))?;
        Ok(())
    }
    fn now(&mut self) -> Option<i64> {
        let milliseconds: i64 = refmd_plugin_sdk::call("time.now", &Value::Null).ok()?;
        Some(milliseconds / 1000)
    }
}

/// Reads response headers given as an object or as a list of name and value
/// pairs.
fn decode_response(fetched: Fetched) -> Result<HttpResponse, GitError> {
    let headers = match fetched.headers {
        Value::Object(map) => map
            .into_iter()
            .filter_map(|(name, value)| value.as_str().map(|value| (name, value.to_owned())))
            .collect(),
        Value::Array(pairs) => pairs
            .into_iter()
            .filter_map(|pair| {
                let name = pair.get(0)?.as_str()?.to_owned();
                let value = pair.get(1)?.as_str()?.to_owned();
                Some((name, value))
            })
            .collect(),
        _ => Vec::new(),
    };
    let body = match fetched.body {
        Some(body) => STANDARD
            .decode(body)
            .map_err(|_| GitError::Host("invalid response body".into()))?,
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
    let day: i64 = day.parse().ok()?;
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .iter()
    .position(|name| name == month)? as i64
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

/// Days since 1970-01-01 of a proleptic Gregorian date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_index = (month + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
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
        let fetched: Fetched = serde_json::from_value(
            json!({ "status": 200, "headers": { "Date": "x" }, "body": "aGk=" }),
        )
        .unwrap();
        let response = decode_response(fetched).unwrap();
        assert_eq!(response.body, b"hi");
        assert_eq!(response.header("date"), Some("x"));
        let fetched: Fetched = serde_json::from_value(
            json!({ "status": 401, "headers": [["WWW-Authenticate", "Basic"]] }),
        )
        .unwrap();
        assert_eq!(
            decode_response(fetched).unwrap().header("www-authenticate"),
            Some("Basic")
        );
    }
}
