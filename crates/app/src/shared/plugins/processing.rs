//! Document processing by plugins (docs/plugins.md, section 6.7):
//! conversions that turn a document into a new text, import formats that
//! turn a file into Markdown documents, and export formats that turn a
//! document into a file. These are the entry points both clients' import,
//! export, and document menus use; the client picks and saves the files.

use std::collections::BTreeMap;
use std::rc::Rc;

use base64ct::{Base64, Encoding as _};
use gpui_kit::App;
use refmd_plugins::PluginError;
use serde_json::{Value, json};

use super::{Host, Processor, ProcessorKind, enabled, processors};
use crate::shared::backend::Backend;
use crate::shared::model::ItemId;

/// The largest text or file a processor may return.
pub const MAX_CONTENT: usize = 64 * 1024 * 1024;
/// The most documents one import may create.
pub const MAX_DOCUMENTS: usize = 10_000;

/// An attachment returned beside an imported document (section 6.7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportedAttachment {
    pub name: String,
    pub media_type: String,
    pub content: Vec<u8>,
}

/// A Markdown document an import format returned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportedDocument {
    /// The titles of the folders it goes in, outermost first.
    pub folders: Vec<String>,
    pub title: String,
    pub text: String,
    pub attachments: Vec<ImportedAttachment>,
}

/// A file an export format returned, which the user saves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExportedFile {
    pub name: String,
    pub content: Vec<u8>,
}

/// The conversions of the plugins that are turned on, such as formatting.
pub fn conversions(host: &Host) -> Vec<Processor> {
    of_kind(host, |kind| matches!(kind, ProcessorKind::Convert))
}

/// The import formats of the plugins that are turned on.
pub fn import_formats(host: &Host) -> Vec<Processor> {
    of_kind(host, |kind| matches!(kind, ProcessorKind::Import { .. }))
}

/// The export formats of the plugins that are turned on.
pub fn export_formats(host: &Host) -> Vec<Processor> {
    of_kind(host, |kind| matches!(kind, ProcessorKind::Export { .. }))
}

fn of_kind(host: &Host, wanted: impl Fn(&ProcessorKind) -> bool) -> Vec<Processor> {
    processors(&enabled(host.as_ref()))
        .into_iter()
        .filter(|processor| wanted(&processor.kind))
        .collect()
}

/// Runs a conversion of a document's text; returns the new text.
pub async fn convert(
    host: Host,
    processor: Processor,
    document: String,
    text: String,
    cx: &gpui_kit::AsyncApp,
) -> Result<String, PluginError> {
    let reply = request(
        &host,
        &processor,
        "process.convert",
        json!({ "processor": processor.id, "document": document, "text": text }),
        vec![document],
        cx,
    )?;
    read_text(&reply.await?)
}

/// Runs an import format on a file; returns the documents it makes.
pub async fn import(
    host: Host,
    processor: Processor,
    name: String,
    content: Vec<u8>,
    cx: &gpui_kit::AsyncApp,
) -> Result<Vec<ImportedDocument>, PluginError> {
    let reply = request(
        &host,
        &processor,
        "process.import",
        json!({
            "processor": processor.id,
            "name": name,
            "content": Base64::encode_string(&content),
        }),
        Vec::new(),
        cx,
    )?;
    read_imported(&reply.await?)
}

/// Runs an export format on a document with optional theme, fonts, media, and
/// export options; returns the file to save.
#[allow(clippy::too_many_arguments)]
pub async fn export_with_context(
    host: Host,
    processor: Processor,
    document: String,
    title: String,
    text: String,
    options: Option<Value>,
    theme: Option<Value>,
    fonts: Option<Value>,
    media: Option<BTreeMap<String, String>>,
    cx: &gpui_kit::AsyncApp,
) -> Result<ExportedFile, PluginError> {
    let ProcessorKind::Export { extension } = &processor.kind else {
        return Err(PluginError::invalid("not an export format"));
    };
    let extension = extension.clone();
    let mut payload = json!({
        "processor": processor.id,
        "document": document,
        "title": title,
        "text": text,
    });
    if let Some(options) = options {
        payload["options"] = options;
    }
    if let Some(theme) = theme {
        payload["theme"] = theme;
    }
    if let Some(fonts) = fonts {
        payload["fonts"] = fonts;
    }
    if let Some(media) = media
        && !media.is_empty()
    {
        payload["media"] = json!(media);
    }
    let reply = request(
        &host,
        &processor,
        "process.export",
        payload,
        vec![document],
        cx,
    )?;
    read_exported(&reply.await?, &extension)
}

/// Runs an export format on a document; returns the file to save.
pub async fn export(
    host: Host,
    processor: Processor,
    document: String,
    title: String,
    text: String,
    cx: &gpui_kit::AsyncApp,
) -> Result<ExportedFile, PluginError> {
    export_with_context(
        host, processor, document, title, text, None, None, None, None, cx,
    )
    .await
}

fn request(
    host: &Host,
    processor: &Processor,
    method: &str,
    params: Value,
    documents: Vec<String>,
    cx: &gpui_kit::AsyncApp,
) -> Result<super::PluginReply, PluginError> {
    Ok(cx.update(|cx: &mut App| host.request(&processor.plugin, method, params, documents, cx)))
}

/// The text a conversion returned.
pub fn read_text(result: &Value) -> Result<String, PluginError> {
    let text = result["text"]
        .as_str()
        .ok_or_else(|| PluginError::invalid("a conversion returns {\"text\"}"))?;
    if text.len() > MAX_CONTENT {
        return Err(PluginError::limit("the text is too large"));
    }
    Ok(text.to_owned())
}

/// The documents an import format returned: each with a path of folder
/// titles and its title joined by `/`, and its Markdown text.
pub fn read_imported(result: &Value) -> Result<Vec<ImportedDocument>, PluginError> {
    let documents = result["documents"]
        .as_array()
        .ok_or_else(|| PluginError::invalid("an import returns {\"documents\"}"))?;
    if documents.len() > MAX_DOCUMENTS {
        return Err(PluginError::limit("too many documents"));
    }
    let mut total = 0;
    documents
        .iter()
        .map(|document| {
            let path = document["path"].as_str().unwrap_or_default();
            let text = document["text"].as_str().unwrap_or_default();
            total += text.len();
            if total > MAX_CONTENT {
                return Err(PluginError::limit("the documents are too large"));
            }
            let mut parts: Vec<String> = Vec::new();
            for part in path.split('/') {
                let part = part.trim();
                if part.is_empty()
                    || part == "."
                    || part == ".."
                    || part.chars().any(char::is_control)
                {
                    return Err(PluginError::invalid(format!(
                        "{path:?} is not a path of folder titles and a title"
                    )));
                }
                parts.push(part.to_owned());
            }
            let title = parts.pop().unwrap_or_default();
            let mut attachments = Vec::new();
            if let Some(items) = document.get("attachments").and_then(Value::as_array) {
                for item in items {
                    let name = item["name"].as_str().unwrap_or("attachment").trim();
                    let media_type = item["type"]
                        .as_str()
                        .unwrap_or("application/octet-stream")
                        .to_owned();
                    let content = item["content"].as_str().ok_or_else(|| {
                        PluginError::invalid("an attachment needs base64 content")
                    })?;
                    if content.len() / 4 * 3 > MAX_CONTENT {
                        return Err(PluginError::limit("the attachment is too large"));
                    }
                    let bytes = Base64::decode_vec(content)
                        .map_err(|_| PluginError::invalid("the attachment is not base64"))?;
                    total += bytes.len();
                    if total > MAX_CONTENT {
                        return Err(PluginError::limit("the import is too large"));
                    }
                    attachments.push(ImportedAttachment {
                        name: if name.is_empty() {
                            "attachment".to_owned()
                        } else {
                            name.to_owned()
                        },
                        media_type,
                        content: bytes,
                    });
                }
            }
            Ok(ImportedDocument {
                folders: parts,
                title,
                text: text.to_owned(),
                attachments,
            })
        })
        .collect()
}

/// The file an export format returned, named as a plain file name with the
/// format's extension.
pub fn read_exported(result: &Value, extension: &str) -> Result<ExportedFile, PluginError> {
    let name = result["name"].as_str().unwrap_or_default().trim();
    let content = result["content"]
        .as_str()
        .ok_or_else(|| PluginError::invalid("an export returns {\"name\", \"content\"}"))?;
    if content.len() / 4 * 3 > MAX_CONTENT {
        return Err(PluginError::limit("the file is too large"));
    }
    let content = Base64::decode_vec(content)
        .map_err(|_| PluginError::invalid("the content is not base64"))?;
    let plain = !name.is_empty()
        && name != "."
        && name != ".."
        && name.len() <= 255
        && !name.contains(['/', '\\', ':'])
        && !name.chars().any(char::is_control);
    let mut name = if plain {
        name.to_owned()
    } else {
        "export".to_owned()
    };
    let suffix = format!(".{extension}");
    if !name.to_ascii_lowercase().ends_with(&suffix) {
        name.push_str(&suffix);
    }
    Ok(ExportedFile { name, content })
}

/// Creates the documents an import made in a workspace, under `parent` or
/// at its top level, with their folders, reusing the folders this import
/// creates. Returns how many documents it created.
pub async fn create_imported<B: Backend + ?Sized>(
    backend: Rc<B>,
    workspace: ItemId,
    parent: Option<ItemId>,
    documents: Vec<ImportedDocument>,
) -> Result<usize, String> {
    let mut folders: BTreeMap<Vec<String>, ItemId> = BTreeMap::new();
    let mut created = 0;
    for document in documents {
        let mut place = parent;
        for depth in 1..=document.folders.len() {
            let path = document.folders[..depth].to_vec();
            let folder = match folders.get(&path) {
                Some(folder) => *folder,
                None => {
                    let folder = backend
                        .create_document(
                            workspace,
                            path[depth - 1].clone(),
                            refmd_web_api::KIND_FOLDER.to_owned(),
                            place,
                        )
                        .await?;
                    folders.insert(path, folder);
                    folder
                }
            };
            place = Some(folder);
        }
        let resource = backend
            .create_document(
                workspace,
                document.title,
                refmd_web_api::KIND_MARKDOWN.to_owned(),
                place,
            )
            .await?;
        let mut text = document.text;
        for (index, attachment) in document.attachments.into_iter().enumerate() {
            let (_, path) = backend
                .attach_bytes(
                    workspace,
                    resource,
                    attachment.name.clone(),
                    attachment.content,
                )
                .await?;
            let label = attachment.name.replace(['[', ']'], "");
            let link = if attachment.media_type.starts_with("image/") {
                format!("![{label}]({path})")
            } else {
                format!("[{label}]({path})")
            };
            let placeholder = format!("{{{{attachment:{}}}}}", index + 1);
            text = text.replace(&placeholder, &link);
        }
        if !text.is_empty() {
            backend.set_text(workspace, resource, text).await?;
        }
        created += 1;
    }
    Ok(created)
}
