//! Comment, version history, and attachment handlers.

use super::*;

pub(super) async fn handle(call: Call, tab_changes: &mut TabChanges) -> Result<Reply, String> {
    match call {
        Call::DocumentComments {
            workspace,
            resource,
        } => {
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            with_engine(|engine| {
                let threads = engine.comments(workspace, resource)?;
                Ok(Reply::MemberComments {
                    threads: threads
                        .into_iter()
                        .map(|thread| MemberThread {
                            id: encode_id(&thread.thread),
                            resolved: thread.resolved,
                            range: thread
                                .range
                                .map(|range| range.start as u64..range.end as u64),
                            comments: thread
                                .comments
                                .into_iter()
                                .map(|comment| MemberComment {
                                    id: encode_id(&comment.comment),
                                    author: comment.author.as_ref().map(encode_id),
                                    author_email: comment
                                        .author
                                        .and_then(|account| engine.person_name(account)),
                                    text: comment.text,
                                    created: comment.created,
                                    edited: comment.edited,
                                    deleted: comment.deleted,
                                    mine: comment.mine,
                                    pending: comment.pending,
                                })
                                .collect(),
                        })
                        .collect(),
                })
            })
        }
        Call::PostComment {
            workspace,
            resource,
            thread,
            range,
            text,
        } => {
            let (ws_key, res_key) = (workspace.clone(), resource.clone());
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            let thread = thread.as_deref().map(id).transpose()?;
            let reply = change(|engine| {
                engine
                    .post_comment(
                        workspace,
                        resource,
                        thread,
                        range.map(|range| range.start as usize..range.end as usize),
                        &text,
                        now(),
                    )
                    .map(|_| ())
            })?;
            tab_changes.document(ws_key, res_key);
            Ok(reply)
        }
        Call::EditComment {
            workspace,
            resource,
            comment,
            text,
        } => {
            let (ws_key, res_key) = (workspace.clone(), resource.clone());
            let (workspace, resource, comment) = (id(&workspace)?, id(&resource)?, id(&comment)?);
            let reply =
                change(|engine| engine.edit_comment(workspace, resource, comment, &text, now()))?;
            tab_changes.document(ws_key, res_key);
            Ok(reply)
        }
        Call::DeleteComment {
            workspace,
            resource,
            comment,
        } => {
            let (ws_key, res_key) = (workspace.clone(), resource.clone());
            let (workspace, resource, comment) = (id(&workspace)?, id(&resource)?, id(&comment)?);
            let reply =
                change(|engine| engine.delete_comment(workspace, resource, comment, now()))?;
            tab_changes.document(ws_key, res_key);
            Ok(reply)
        }
        Call::ResolveThread {
            workspace,
            resource,
            thread,
            resolved,
        } => {
            let (ws_key, res_key) = (workspace.clone(), resource.clone());
            let (workspace, resource, thread) = (id(&workspace)?, id(&resource)?, id(&thread)?);
            let reply = change(|engine| {
                engine.resolve_thread(workspace, resource, thread, resolved, now())
            })?;
            tab_changes.document(ws_key, res_key);
            Ok(reply)
        }
        Call::Versions {
            workspace,
            resource,
        } => {
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            with_engine(|engine| {
                let versions = engine.document_versions(workspace, resource)?;
                Ok(Reply::Versions {
                    versions: versions
                        .into_iter()
                        .map(|version| Version {
                            peer: version.peer,
                            counter: version.counter,
                            at: version.at,
                            author: version.author.as_ref().map(encode_id),
                            author_email: version
                                .author
                                .and_then(|account| engine.person_name(account)),
                            mine: version.mine,
                            own_account: version.own_account,
                        })
                        .collect(),
                    can_edit: engine
                        .permissions(workspace)
                        .is_some_and(|permissions| permissions.contains(Permission::Edit)),
                })
            })
        }
        Call::VersionText {
            workspace,
            resource,
            version,
        } => {
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            let version = engine_version(&version)?;
            with_engine(|engine| {
                Ok(Reply::VersionText {
                    text: engine.document_text_at(workspace, resource, &version)?,
                })
            })
        }
        Call::RestoreVersion {
            workspace,
            resource,
            version,
        } => {
            let (ws_key, res_key) = (workspace.clone(), resource.clone());
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            let version = engine_version(&version)?;
            let reply = change(|engine| {
                engine
                    .restore_version(workspace, resource, &version, now())
                    .map(|_| ())
            })?;
            tab_changes.document(ws_key, res_key);
            Ok(reply)
        }
        Call::Attach {
            workspace,
            resource,
            name,
            data,
        } => {
            let (ws_key, res_key) = (workspace.clone(), resource.clone());
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            let data = super::messages::decode_bytes(&data)
                .ok_or_else(|| "the file is not base64".to_owned())?;
            let (attachment, path) = with_engine(|engine| {
                engine.add_named_attachment(workspace, resource, &name, &data, now())
            })?;
            changed();
            tab_changes.document(ws_key, res_key);
            Ok(Reply::Attached {
                id: encode_id(&attachment),
                path,
            })
        }
        Call::DocumentAttachments {
            workspace,
            resource,
        } => {
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            let entries = with_engine(|engine| {
                Ok(engine
                    .document_attachments(workspace, resource)?
                    .into_iter()
                    .map(|(path, attachment)| (path, encode_id(&attachment)))
                    .collect())
            })?;
            Ok(Reply::DocumentAttachments { entries })
        }
        Call::Attachment {
            workspace,
            attachment,
        } => attachment_data(id(&workspace)?, id(&attachment)?).await,
        Call::AttachmentStatus {
            workspace,
            attachment,
        } => {
            let (workspace, attachment) = (id(&workspace)?, id(&attachment)?);
            let status = with_engine(|engine| engine.attachment_status(workspace, attachment))?;
            Ok(Reply::AttachmentStatus {
                status: status.map(|status| super::messages::AttachmentStatus {
                    chunks: status.chunks,
                    held: status.held,
                    size: status.size,
                }),
            })
        }
        other => Err(format!("unsupported request: {other:?}")),
    }
}

/// An attachment's contents, with the chunks this browser lacks downloaded
/// first.
async fn attachment_data(workspace: Id, attachment: Id) -> Result<Reply, String> {
    let missing = with_engine(|engine| engine.missing_chunks(workspace, attachment))?;
    for index in missing {
        let Ok(bytes) = http::download_chunk(workspace, attachment, index).await else {
            // Offline, or not yet uploaded: shown once it can be had.
            return Ok(Reply::Attachment { data: None });
        };
        with_engine(|engine| {
            engine.store_downloaded_chunk(workspace, attachment, index, &bytes, now())
        })?;
    }
    let data = with_engine(|engine| engine.attachment_data(workspace, attachment))?;
    if data.is_some() {
        // The cache keeps to its limit, never dropping what was just opened.
        let limit = cache_limit().await;
        with_engine(|engine| {
            engine.touch_attachment(workspace, attachment, now())?;
            engine.evict_attachments(limit, &[(workspace, attachment)])
        })?;
    }
    Ok(Reply::Attachment {
        data: data.map(|data| super::messages::encode_bytes(&data)),
    })
}

/// The size limit of this browser's attachment chunk cache (docs/storage.md,
/// section 6): the device setting if one is set, else the smaller of 500 MiB
/// and a fifth of the storage the browser grants this origin.
async fn cache_limit() -> u64 {
    const DEFAULT: u64 = 500 * 1024 * 1024;
    let setting =
        with_engine(|engine| engine.device_setting(crate::attachments::CACHE_LIMIT_SETTING))
            .ok()
            .flatten()
            .and_then(|value| String::from_utf8(value).ok()?.trim().parse::<u64>().ok());
    if let Some(limit) = setting {
        return limit;
    }
    match storage_quota().await {
        Some(quota) => DEFAULT.min(quota / 5),
        None => DEFAULT,
    }
}

/// The storage quota of this origin, from `navigator.storage.estimate()`.
async fn storage_quota() -> Option<u64> {
    use js_sys::{Function, Promise, Reflect};
    use wasm_bindgen::JsCast as _;
    let navigator = Reflect::get(&js_sys::global(), &"navigator".into()).ok()?;
    let storage = Reflect::get(&navigator, &"storage".into()).ok()?;
    let estimate: Function = Reflect::get(&storage, &"estimate".into())
        .ok()?
        .dyn_into()
        .ok()?;
    let promise: Promise = estimate.call0(&storage).ok()?.dyn_into().ok()?;
    let estimate = wasm_bindgen_futures::JsFuture::from(promise).await.ok()?;
    let quota = Reflect::get(&estimate, &"quota".into()).ok()?.as_f64()?;
    (quota > 0.).then_some(quota as u64)
}
