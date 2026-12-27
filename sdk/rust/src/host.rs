//! Typed wrappers for every RefMD plugin host function (`docs/plugins.md`,
//! sections 2.4, 2.5, 2.6, and 9.3), so a misspelled method name or parameter
//! fails to compile.

use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::collections::BTreeMap;

use crate::{Error, call};

fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// Summary of a document returned by `documents.list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentSummary {
    pub document: String,
    pub workspace: String,
    pub title: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub path: String,
    #[serde(rename = "type", default, deserialize_with = "null_as_default")]
    pub kind: String,
    #[serde(default)]
    pub parent: Option<String>,
}

/// Summary of a folder returned by `folders.list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderSummary {
    pub folder: String,
    pub workspace: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub parent: Option<String>,
}

/// Filter criteria for `documents.query` (`docs/plugins.md`, section 2.4).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DocumentFilter {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub folder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub front_matter: Option<serde_json::Map<String, Value>>,
}

/// Parameters for `documents.query` (`docs/plugins.md`, section 2.4).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DocumentQuery {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fields: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter: Option<DocumentFilter>,
}

/// Metadata of one document returned by `documents.query` (section 2.6).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DocumentMetadata {
    pub document: String,
    pub workspace: String,
    pub title: String,
    #[serde(rename = "type", default, deserialize_with = "null_as_default")]
    pub kind: String,
    #[serde(default)]
    pub parent: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub path: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub front_matter: Value,
    #[serde(default)]
    pub headings: Vec<Value>,
    #[serde(default)]
    pub links: Vec<Value>,
    #[serde(default)]
    pub embeds: Vec<Value>,
    #[serde(default)]
    pub block_ids: Vec<Value>,
    #[serde(default)]
    pub tasks: Vec<Value>,
    #[serde(default)]
    pub created: Option<u64>,
    #[serde(default)]
    pub modified: Option<u64>,
    #[serde(default)]
    pub length: Option<usize>,
}

/// Parameters for `search`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchQuery {
    pub query: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

/// One search match returned by `search`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHit {
    pub document: String,
    pub workspace: String,
    pub title: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub excerpt: String,
}

/// One outgoing link returned by `links.outgoing`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutgoingLink {
    #[serde(default)]
    pub document: Option<String>,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub text: String,
}

/// One revision entry returned by `history.list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentRevision {
    pub version: String,
    pub at: u64,
    pub mine: bool,
    #[serde(default)]
    pub author: Option<String>,
}

/// Reconstructed document snapshot returned by `history.get`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentSnapshot {
    pub document: String,
    pub version: String,
    pub at: u64,
    pub mine: bool,
    #[serde(default)]
    pub author: Option<String>,
    #[serde(default, deserialize_with = "null_as_default")]
    pub text: String,
}

/// One comment inside a [`CommentThread`] returned by `comments.list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommentEntry {
    pub comment: String,
    #[serde(default)]
    pub author: Option<String>,
    pub mine: bool,
    #[serde(default, deserialize_with = "null_as_default")]
    pub text: String,
    pub created: u64,
    #[serde(default)]
    pub edited: Option<u64>,
    #[serde(default)]
    pub deleted: bool,
}

/// One comment thread returned by `comments.list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommentThread {
    pub thread: String,
    pub resolved: bool,
    #[serde(default)]
    pub range: Option<SelectionRange>,
    #[serde(default)]
    pub comments: Vec<CommentEntry>,
}

/// Parameters for `comments.create`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateComment {
    pub document: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range: Option<SelectionRange>,
}

/// Result of `comments.create`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedComment {
    pub thread: String,
    pub comment: String,
}

/// Result of `comments.resolve`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedCommentThread {
    pub thread: String,
    pub resolved: bool,
}

/// A document's full text and metadata returned by `document.get`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Document {
    pub document: String,
    pub workspace: String,
    pub title: String,
    #[serde(rename = "type", default, deserialize_with = "null_as_default")]
    pub kind: String,
    #[serde(default, deserialize_with = "null_as_default")]
    pub text: String,
}

/// Parameters for `document.create`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateDocument {
    pub workspace: String,
    pub title: String,
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// Result of `document.create`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedDocument {
    pub document: String,
}

/// Result of `folder.create`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedFolder {
    pub folder: String,
}

/// Parameters for `document.edit`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EditDocument {
    pub document: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub insert: Option<String>,
}

impl EditDocument {
    /// Replaces the entire text of `document`.
    pub fn replace_all(document: impl Into<String>, text: impl Into<String>) -> Self {
        Self {
            document: document.into(),
            text: Some(text.into()),
            start: None,
            end: None,
            insert: None,
        }
    }

    /// Replaces the byte range `start..end` of `document` with `insert`.
    pub fn replace_range(
        document: impl Into<String>,
        start: usize,
        end: usize,
        insert: impl Into<String>,
    ) -> Self {
        Self {
            document: document.into(),
            text: None,
            start: Some(start),
            end: Some(end),
            insert: Some(insert.into()),
        }
    }
}

/// Metadata of an attached file returned by `attachments.list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentInfo {
    pub attachment: String,
    pub name: String,
    #[serde(rename = "type", default)]
    pub media_type: String,
    #[serde(default)]
    pub size: Option<u64>,
}

/// Content of an attached file returned by `attachment.get` (base64).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentContent {
    #[serde(default)]
    pub name: String,
    #[serde(rename = "type", default)]
    pub media_type: String,
    #[serde(default)]
    pub content: String,
}

/// Parameters for `attachment.create` (`content` is base64).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CreateAttachment {
    pub document: String,
    pub name: String,
    #[serde(rename = "type")]
    pub media_type: String,
    pub content: String,
}

/// Result of `attachment.create`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedAttachment {
    pub attachment: String,
    pub link: String,
}

/// Where plugin data is stored (section 6.8).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataPlace {
    Workspace(String),
    Document(String),
    TypeDocument(String),
}

/// Parameters for `fetch` (section 2.5).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FetchRequest {
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

/// Framing mode for `network.stream` (section 2.5).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamFormat {
    Auto,
    Sse,
    Lines,
    Bytes,
}

/// Parameters for `network.stream` (section 2.5).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StreamRequest {
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub format: Option<StreamFormat>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
}

/// Handle returned by `network.stream`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartedStream {
    pub stream: String,
}

/// Result of `network.fetch` (section 2.5).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FetchResponse {
    pub status: u16,
    #[serde(default)]
    pub headers: Value,
    #[serde(default)]
    pub body: Option<String>,
}

impl FetchResponse {
    /// Reads response headers whether returned as a JSON object or an array of
    /// `[name, value]` pairs.
    pub fn header_pairs(&self) -> Vec<(String, String)> {
        match &self.headers {
            Value::Object(map) => map
                .iter()
                .filter_map(|(name, value)| value.as_str().map(|v| (name.clone(), v.to_owned())))
                .collect(),
            Value::Array(pairs) => pairs
                .iter()
                .filter_map(|pair| {
                    let pair = pair.as_array()?;
                    Some((
                        pair.first()?.as_str()?.to_owned(),
                        pair.get(1)?.as_str()?.to_owned(),
                    ))
                })
                .collect(),
            _ => Vec::new(),
        }
    }
}

/// A UTF-8 byte selection range inside a document for `workspace.open`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SelectionRange {
    pub start: usize,
    pub end: usize,
}

/// Position inside a document for `workspace.open`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenPosition {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heading: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub select: Option<SelectionRange>,
}

/// Parameters for `workspace.open`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct OpenTarget {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub view: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub place: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<OpenPosition>,
}

/// One open tab returned by `workspace.tabs`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenTab {
    pub pane: String,
    #[serde(default)]
    pub document: Option<String>,
    #[serde(default)]
    pub view: Option<String>,
    pub title: String,
    pub active: bool,
}

/// One client command returned by `commands.list`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientCommand {
    pub command: String,
    pub title: String,
}

/// Typed builder for a view answer (section 5.1).
#[derive(Clone, Debug, Serialize)]
pub struct ViewAnswer<T: Serialize> {
    pub template: String,
    pub data: T,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

impl<T: Serialize> ViewAnswer<T> {
    pub fn new(template: impl Into<String>, data: T) -> Self {
        Self {
            template: template.into(),
            data,
            title: None,
        }
    }

    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn to_value(&self) -> Result<Value, Error> {
        serde_json::to_value(self).map_err(|error| Error::failed(error.to_string()))
    }
}

pub fn documents_list(workspace: Option<&str>) -> Result<Vec<DocumentSummary>, Error> {
    let params = match workspace {
        Some(ws) => json!({ "workspace": ws }),
        None => json!({}),
    };
    call("documents.list", &params)
}

pub fn documents_query(query: &DocumentQuery) -> Result<Vec<DocumentMetadata>, Error> {
    call("documents.query", query)
}

pub fn folders_list(workspace: Option<&str>) -> Result<Vec<FolderSummary>, Error> {
    let params = match workspace {
        Some(ws) => json!({ "workspace": ws }),
        None => json!({}),
    };
    call("folders.list", &params)
}

pub fn search(query: &SearchQuery) -> Result<Vec<SearchHit>, Error> {
    call("search", query)
}

pub fn links_outgoing(document: &str) -> Result<Vec<OutgoingLink>, Error> {
    call("links.outgoing", &json!({ "document": document }))
}

pub fn links_backlinks(document: &str) -> Result<Vec<DocumentSummary>, Error> {
    call("links.backlinks", &json!({ "document": document }))
}

pub fn history_list(document: &str, limit: Option<usize>) -> Result<Vec<DocumentRevision>, Error> {
    let params = match limit {
        Some(limit) => json!({ "document": document, "limit": limit }),
        None => json!({ "document": document }),
    };
    call("history.list", &params)
}

pub fn history_get(document: &str, version: &str) -> Result<DocumentSnapshot, Error> {
    call(
        "history.get",
        &json!({ "document": document, "version": version }),
    )
}

pub fn comments_list(document: &str) -> Result<Vec<CommentThread>, Error> {
    call("comments.list", &json!({ "document": document }))
}

pub fn comments_create(request: &CreateComment) -> Result<CreatedComment, Error> {
    call("comments.create", request)
}

pub fn comments_resolve(
    document: &str,
    thread: &str,
    resolved: bool,
) -> Result<ResolvedCommentThread, Error> {
    call(
        "comments.resolve",
        &json!({ "document": document, "thread": thread, "resolved": resolved }),
    )
}

pub fn document_get(document: &str) -> Result<Document, Error> {
    call("document.get", &json!({ "document": document }))
}

pub fn document_create(request: &CreateDocument) -> Result<CreatedDocument, Error> {
    call("document.create", request)
}

pub fn document_edit(request: &EditDocument) -> Result<(), Error> {
    let _: Value = call("document.edit", request)?;
    Ok(())
}

pub fn document_rename(document: &str, title: &str) -> Result<(), Error> {
    let _: Value = call(
        "document.rename",
        &json!({ "document": document, "title": title }),
    )?;
    Ok(())
}

pub fn document_move(document: &str, parent: Option<&str>) -> Result<(), Error> {
    let _: Value = call(
        "document.move",
        &json!({ "document": document, "parent": parent }),
    )?;
    Ok(())
}

pub fn document_delete(document: &str) -> Result<(), Error> {
    let _: Value = call("document.delete", &json!({ "document": document }))?;
    Ok(())
}

pub fn folder_create(
    workspace: &str,
    title: &str,
    parent: Option<&str>,
) -> Result<CreatedFolder, Error> {
    call(
        "folder.create",
        &json!({ "workspace": workspace, "title": title, "parent": parent }),
    )
}

pub fn folder_rename(folder: &str, title: &str) -> Result<(), Error> {
    let _: Value = call(
        "folder.rename",
        &json!({ "folder": folder, "title": title }),
    )?;
    Ok(())
}

pub fn folder_move(folder: &str, parent: Option<&str>) -> Result<(), Error> {
    let _: Value = call(
        "folder.move",
        &json!({ "folder": folder, "parent": parent }),
    )?;
    Ok(())
}

pub fn folder_delete(folder: &str) -> Result<(), Error> {
    let _: Value = call("folder.delete", &json!({ "folder": folder }))?;
    Ok(())
}

pub fn attachments_list(document: &str) -> Result<Vec<AttachmentInfo>, Error> {
    call("attachments.list", &json!({ "document": document }))
}

pub fn attachment_get(attachment: &str) -> Result<AttachmentContent, Error> {
    call("attachment.get", &json!({ "attachment": attachment }))
}

pub fn attachment_create(request: &CreateAttachment) -> Result<CreatedAttachment, Error> {
    call("attachment.create", request)
}

pub fn attachment_delete(attachment: &str) -> Result<bool, Error> {
    let value: Value = call("attachment.delete", &json!({ "attachment": attachment }))?;
    Ok(value["deleted"].as_bool().unwrap_or(false))
}

pub fn data_get<T: DeserializeOwned>(place: &DataPlace) -> Result<Option<T>, Error> {
    let value: Value = call("data.get", &json!({ "place": place }))?;
    if value.is_null() {
        return Ok(None);
    }
    serde_json::from_value(value)
        .map(Some)
        .map_err(|error| Error::failed(error.to_string()))
}

pub fn data_set<T: Serialize>(place: &DataPlace, value: &T) -> Result<(), Error> {
    let _: Value = call("data.set", &json!({ "place": place, "value": value }))?;
    Ok(())
}

pub fn data_patch(place: &DataPlace, ops: &[Value]) -> Result<(), Error> {
    if ops.is_empty() {
        return Ok(());
    }
    let _: Value = call("data.patch", &json!({ "place": place, "ops": ops }))?;
    Ok(())
}

pub fn credential_get(name: &str) -> Result<Option<String>, Error> {
    call("credentials.get", &json!({ "name": name }))
}

pub fn credential_set(name: &str, value: Option<&str>) -> Result<(), Error> {
    let _: Value = call("credentials.set", &json!({ "name": name, "value": value }))?;
    Ok(())
}

pub fn fetch(request: &FetchRequest) -> Result<FetchResponse, Error> {
    call("network.fetch", request)
}

pub fn network_stream(request: &StreamRequest) -> Result<StartedStream, Error> {
    call("network.stream", request)
}

pub fn network_cancel(stream: &str) -> Result<(), Error> {
    let _: Value = call("network.cancel", &json!({ "stream": stream }))?;
    Ok(())
}

pub fn notify(title: &str, body: &str) -> Result<(), Error> {
    let _: Value = call("notify", &json!({ "title": title, "body": body }))?;
    Ok(())
}

/// Reports live progress for the active plugin request via `progress.set`.
/// Pass an empty `label` (or call [`progress_clear`]) to hide the progress indicator.
pub fn progress_set(label: &str, current: Option<u64>, total: Option<u64>) -> Result<(), Error> {
    let _: Value = call(
        "progress.set",
        &json!({ "label": label, "current": current, "total": total }),
    )?;
    Ok(())
}

/// Clears any active progress indicator reported by this plugin.
pub fn progress_clear() -> Result<(), Error> {
    progress_set("", None, None)
}

pub fn workspace_open(target: &OpenTarget) -> Result<(), Error> {
    let _: Value = call("workspace.open", target)?;
    Ok(())
}

pub fn workspace_tabs() -> Result<Vec<OpenTab>, Error> {
    call("workspace.tabs", &json!({}))
}

pub fn view_update(instance: &str, updates: &[Value]) -> Result<(), Error> {
    let _: Value = call(
        "view.update",
        &json!({ "instance": instance, "updates": updates }),
    )?;
    Ok(())
}

/// Schedules or cancels (`delay_ms: None`) a view-scoped timer via `view.timer`.
pub fn view_timer(
    instance: &str,
    id: &str,
    delay_ms: Option<u64>,
    repeat: bool,
) -> Result<(), Error> {
    let _: Value = call(
        "view.timer",
        &json!({
            "instance": instance,
            "id": id,
            "delay_ms": delay_ms,
            "repeat": repeat,
        }),
    )?;
    Ok(())
}

/// Broadcasts or clears (`state: None`) ephemeral view-scoped presence via `view.presence`.
pub fn view_presence<T: Serialize>(instance: &str, state: Option<&T>) -> Result<(), Error> {
    let _: Value = call(
        "view.presence",
        &json!({
            "instance": instance,
            "state": state,
        }),
    )?;
    Ok(())
}

pub fn commands_list() -> Result<Vec<ClientCommand>, Error> {
    call("commands.list", &json!({}))
}

pub fn commands_run(command: &str) -> Result<(), Error> {
    let _: Value = call("commands.run", &json!({ "command": command }))?;
    Ok(())
}

pub fn settings_get<T: DeserializeOwned>() -> Result<Option<T>, Error> {
    let value: Value = call("settings.get", &json!({}))?;
    if value.is_null() {
        return Ok(None);
    }
    serde_json::from_value(value)
        .map(Some)
        .map_err(|error| Error::failed(error.to_string()))
}

pub fn settings_set<T: Serialize>(value: &T) -> Result<(), Error> {
    let _: Value = call("settings.set", &json!({ "value": value }))?;
    Ok(())
}

pub fn time_now() -> Result<u64, Error> {
    call("time.now", &json!({}))
}

pub fn time_offset() -> Result<i64, Error> {
    call("time.offset", &json!({}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_place_and_view_answer_serialize_to_protocol_shape() {
        assert_eq!(
            serde_json::to_value(DataPlace::Workspace("ws1".into())).unwrap(),
            json!({ "workspace": "ws1" })
        );
        assert_eq!(
            serde_json::to_value(DataPlace::Document("ws1.d1".into())).unwrap(),
            json!({ "document": "ws1.d1" })
        );
        assert_eq!(
            serde_json::to_value(DataPlace::TypeDocument("ws1.t1".into())).unwrap(),
            json!({ "type_document": "ws1.t1" })
        );
        let answer = ViewAnswer::new("main", json!({ "count": 3 }))
            .title("Counter")
            .to_value()
            .unwrap();
        assert_eq!(
            answer,
            json!({ "template": "main", "data": { "count": 3 }, "title": "Counter" })
        );
    }

    #[test]
    fn stream_and_comment_requests_serialize_to_protocol_shape() {
        let stream = StreamRequest {
            url: "http://localhost:11434/api/chat".into(),
            method: Some("POST".into()),
            headers: BTreeMap::new(),
            body: Some("e30=".into()),
            format: Some(StreamFormat::Lines),
            instance: Some("inst-1".into()),
        };
        assert_eq!(
            serde_json::to_value(&stream).unwrap(),
            json!({
                "url": "http://localhost:11434/api/chat",
                "method": "POST",
                "body": "e30=",
                "format": "lines",
                "instance": "inst-1",
            })
        );
        let comment = CreateComment {
            document: "ws1.d1".into(),
            text: "Looks good".into(),
            thread: None,
            range: Some(SelectionRange { start: 0, end: 5 }),
        };
        assert_eq!(
            serde_json::to_value(&comment).unwrap(),
            json!({
                "document": "ws1.d1",
                "text": "Looks good",
                "range": { "start": 0, "end": 5 },
            })
        );
    }
}
