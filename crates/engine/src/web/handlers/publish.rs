//! Workspace settings, publication, and share-link handlers.

use super::*;

pub(super) async fn handle(call: Call, tab_changes: &mut TabChanges) -> Result<Reply, String> {
    match call {
        Call::WorkspaceSettings { workspace } => {
            let workspace = id(&workspace)?;
            with_engine(|engine| {
                Ok(Reply::WorkspaceSettings {
                    settings: engine.workspace_settings(workspace).map(|settings| {
                        refmd_web_api::WorkspaceSettings {
                            name: settings.name,
                            trash_days: settings.trash_days,
                            history_days: settings.history_days,
                        }
                    }),
                })
            })
        }
        Call::SaveWorkspaceSettings {
            workspace,
            settings,
        } => {
            let ws_key = workspace.clone();
            let workspace = id(&workspace)?;
            let settings = crate::WorkspaceSettingsSummary {
                name: settings.name,
                trash_days: settings.trash_days,
                history_days: settings.history_days,
            };
            let reply =
                change(|engine| engine.change_workspace_settings(workspace, &settings, now()))?;
            tab_changes.workspace(ws_key);
            Ok(reply)
        }
        Call::Retention => with_engine(|engine| {
            let retention = engine.retention();
            let range = |bounds: crate::DayBounds| refmd_web_api::DayRange {
                min: bounds.min,
                max: bounds.max,
            };
            Ok(Reply::Retention {
                retention: refmd_web_api::Retention {
                    trash_days: range(retention.trash_days),
                    history_days: range(retention.history_days),
                },
            })
        }),
        Call::CanPublish {
            workspace,
            resource,
        } => {
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            with_engine(|engine| {
                let document = engine.documents(workspace)?.into_iter().any(|item| {
                    item.resource == resource && item.kind != crate::document::KIND_FOLDER
                });
                let allowed = document
                    && engine
                        .permissions(workspace)
                        .is_some_and(|permissions| permissions.contains(Permission::Publish));
                Ok(Reply::Allowed { allowed })
            })
        }
        Call::PublicationDraft {
            workspace,
            resource,
        } => {
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            with_engine(|engine| {
                let draft = engine.publication_draft(workspace, resource)?;
                Ok(Reply::PublicationDraft {
                    title: draft.title,
                    markdown: draft.markdown,
                })
            })
        }
        Call::Publish {
            workspace,
            resource,
            title,
            markdown,
            listed,
            language,
            theme,
        } => {
            let (ws_key, res_key) = (workspace.clone(), resource.clone());
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            let draft = match (title, markdown) {
                (Some(title), Some(markdown)) => {
                    crate::publication::PublicationDraft { title, markdown }
                }
                _ => with_engine(|engine| engine.publication_draft(workspace, resource))?,
            };
            let theme = theme.and_then(|raw| serde_json::from_str(&raw).ok());
            let reply = publish(workspace, resource, draft, listed, language, theme).await?;
            tab_changes.document(ws_key, res_key);
            Ok(reply)
        }
        Call::PublicationStatus {
            workspace,
            resource,
        } => publication_status(id(&workspace)?, id(&resource)?).await,
        Call::WithdrawPublication {
            workspace,
            resource,
        } => {
            let (ws_key, res_key) = (workspace.clone(), resource.clone());
            let reply = withdraw(id(&workspace)?, id(&resource)?).await?;
            tab_changes.document(ws_key, res_key);
            Ok(reply)
        }
        Call::ShareLinks { workspace } => {
            let workspace = id(&workspace)?;
            with_engine(|engine| {
                Ok(Reply::Links {
                    links: engine
                        .share_links(workspace)?
                        .into_iter()
                        .map(|link| Link {
                            id: encode_id(&link.link),
                            resource: encode_id(&link.resource),
                            level: level_of(link.level),
                            expires: link.expires,
                            guest_limit: link.guest_limit,
                            invitee_name: link.invitee_name,
                            creator: encode_id(&link.creator),
                            has_secret: link.has_secret,
                        })
                        .collect(),
                    can_share: engine.can_share(workspace),
                })
            })
        }
        Call::CreateShareLink {
            workspace,
            resource,
            level: share_level,
            expires,
            guest_limit,
            invitee_name,
            password,
        } => {
            let (workspace, resource) = (id(&workspace)?, id(&resource)?);
            let host = host()?;
            let reply = with_engine(|engine| {
                let link = engine.create_share_link_with(
                    workspace,
                    resource,
                    level(share_level),
                    crate::LinkOptions {
                        expires,
                        guest_limit,
                        invitee_name,
                    },
                    now(),
                )?;
                let url = match engine.share_link_url(workspace, link, &host)? {
                    Some(url) => Some(crate::wrap_share_link_password(
                        url.as_ref(),
                        password.as_deref(),
                    )?),
                    None => None,
                };
                Ok(Reply::LinkCreated {
                    id: encode_id(&link),
                    url,
                })
            })?;
            changed();
            tab_changes.workspace(encode_id(&workspace));
            Ok(reply)
        }
        Call::ShareLinkUrl { workspace, link } => {
            let (workspace, link) = (id(&workspace)?, id(&link)?);
            let host = host()?;
            with_engine(|engine| {
                Ok(Reply::Url {
                    url: engine
                        .share_link_url(workspace, link, &host)?
                        .map(|url| url.to_string()),
                })
            })
        }
        Call::RevokeShareLink { workspace, link } => {
            let ws_key = workspace.clone();
            let (workspace, link) = (id(&workspace)?, id(&link)?);
            let reply = change(|engine| engine.revoke_share_link(workspace, link, now()))?;
            tab_changes.workspace(ws_key);
            Ok(reply)
        }
        Call::ChangeShareLink {
            workspace,
            link,
            expires,
            guest_limit,
        } => {
            let ws_key = workspace.clone();
            let (workspace, link) = (id(&workspace)?, id(&link)?);
            let reply = change(|engine| {
                engine.change_share_link(workspace, link, expires, guest_limit, now())
            })?;
            tab_changes.workspace(ws_key);
            Ok(reply)
        }
        other => Err(format!("unsupported request: {other:?}")),
    }
}

/// Publishes a document's finished text as a plaintext web page, through a
/// request signed for the server over that text, and answers its address.
async fn publish(
    workspace: Id,
    resource: Id,
    publication: crate::publication::PublicationDraft,
    listed: bool,
    language: Option<String>,
    theme: Option<serde_json::Value>,
) -> Result<Reply, String> {
    let engine = shared_engine()?;
    let url = api_client::publish_document(
        &WebTransport,
        &engine,
        workspace,
        resource,
        &publication,
        listed,
        language.as_deref(),
        theme.as_ref(),
        now(),
    )
    .await
    .map_err(map_web_workflow_error)?;
    changed();
    Ok(Reply::Url { url: Some(url) })
}

/// The address of a document's publication and whether search engines may
/// list it, as the server reports them to members.
async fn publication_status(workspace: Id, resource: Id) -> Result<Reply, String> {
    match api_client::publication_status(&WebTransport, workspace, resource)
        .await
        .map_err(map_web_ui_error)?
    {
        Some((url, listed)) => Ok(Reply::Publication {
            url: Some(url),
            listed,
        }),
        None => Ok(Reply::Publication {
            url: None,
            listed: false,
        }),
    }
}

/// Withdraws a document's publication.
async fn withdraw(workspace: Id, resource: Id) -> Result<Reply, String> {
    let engine = shared_engine()?;
    api_client::withdraw_document(&WebTransport, &engine, workspace, resource, now())
        .await
        .map_err(map_web_workflow_error)?;
    changed();
    Ok(Reply::Done)
}
