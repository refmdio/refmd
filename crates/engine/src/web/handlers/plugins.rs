//! Plugin state, settings, and host RPC handlers.

use super::*;

pub(super) async fn handle(call: Call, tab_changes: &mut TabChanges) -> Result<Reply, String> {
    match call {
        Call::PluginState => with_engine(|engine| {
            let records = engine.device_setting("plugins")?;
            let mut modules = Vec::new();
            let parsed: serde_json::Value = records
                .as_deref()
                .and_then(|bytes| serde_json::from_slice(bytes).ok())
                .unwrap_or_default();
            for record in parsed
                .as_object()
                .into_iter()
                .flat_map(|records| records.values())
            {
                let Some(hash) = record["module"].as_str() else {
                    continue;
                };
                if let Some(module) = engine.device_setting(&format!("plugin-module.{hash}"))? {
                    modules.push((hash.to_owned(), super::messages::encode_bytes(&module)));
                }
            }
            Ok(Reply::PluginState {
                records: records.map(|records| super::messages::encode_bytes(&records)),
                modules,
            })
        }),
        Call::SetPluginSetting { name, value } => {
            if name != "plugins" && !name.starts_with("plugin-module.") {
                return Err("not a plugin setting".to_owned());
            }
            let value = value
                .map(|value| {
                    super::messages::decode_bytes(&value)
                        .ok_or_else(|| "the value is not base64".to_owned())
                })
                .transpose()?;
            let reply = with_engine(|engine| {
                engine.set_device_setting(&name, value.as_deref())?;
                Ok(Reply::Done)
            })?;
            tab_changes.account();
            Ok(reply)
        }
        Call::DeletePluginSecrets { plugin } => {
            let reply = with_engine(|engine| {
                engine.delete_plugin_secrets(&plugin)?;
                Ok(Reply::Done)
            })?;
            tab_changes.account();
            Ok(reply)
        }
        Call::WorkspacePlugins { workspace } => {
            let workspace = id(&workspace)?;
            with_engine(|engine| {
                let value = engine.plugin_data(
                    workspace,
                    crate::plugins::DataPlace::Workspace,
                    "org.refmd.workspace.plugins",
                )?;
                Ok(Reply::Setting { value })
            })
        }
        Call::SetWorkspacePlugins { workspace, value } => {
            let ws_key = workspace.clone();
            let workspace = id(&workspace)?;
            let reply = change(|engine| {
                engine.set_plugin_data(
                    workspace,
                    crate::plugins::DataPlace::Workspace,
                    "org.refmd.workspace.plugins",
                    Some(&value),
                    now(),
                )
            })?;
            tab_changes.workspace(ws_key);
            Ok(reply)
        }
        Call::PluginHost {
            plugin,
            types,
            workspaces,
            reads,
            writes,
            writes_comments,
            personal,
            context,
            method,
            params,
        } => {
            let scope = crate::plugin_host::PluginScope {
                plugin,
                types,
                workspaces: workspaces
                    .iter()
                    .map(|workspace| id(workspace))
                    .collect::<Result<_, _>>()?,
                reads,
                writes,
                writes_comments,
                personal,
                context: context.into_iter().collect(),
            };
            let params: serde_json::Value =
                serde_json::from_str(&params).map_err(|error| error.to_string())?;
            let answer =
                with_engine(|engine| Ok(engine.plugin_host_call(&scope, &method, &params, now())))?;
            Ok(match answer {
                Ok(answer) => {
                    if answer.wrote {
                        changed();
                        record_plugin_host_changes(
                            &method,
                            &params,
                            &answer.value,
                            &workspaces,
                            tab_changes,
                        );
                    } else if method == "credentials.set" {
                        tab_changes.account();
                    }
                    Reply::PluginHost {
                        response: serde_json::json!({ "result": answer.value }).to_string(),
                        wrote: answer.wrote,
                        insertion: answer
                            .insertion
                            .map(|(document, end)| (document, end as u64)),
                        opening: answer.opening.map(|opening| opening.to_json().to_string()),
                    }
                }
                Err(error) => Reply::PluginHost {
                    response: serde_json::json!({
                        "error": { "code": error.code, "message": error.message }
                    })
                    .to_string(),
                    wrote: false,
                    insertion: None,
                    opening: None,
                },
            })
        }
        other => Err(format!("unsupported request: {other:?}")),
    }
}

fn split_plugin_doc_id(doc: &str) -> Option<(&str, &str)> {
    doc.split_once('.').or_else(|| doc.split_once('/'))
}

fn record_plugin_host_changes(
    method: &str,
    params: &serde_json::Value,
    result: &serde_json::Value,
    scope_workspaces: &[String],
    tab_changes: &mut TabChanges,
) {
    let mut recorded = false;
    if let Some(doc) = params
        .get("document")
        .or_else(|| params.get("folder"))
        .and_then(serde_json::Value::as_str)
        && let Some((ws, res)) = split_plugin_doc_id(doc)
    {
        tab_changes.document(ws, res);
        recorded = true;
    }
    if method == "attachment.delete"
        && let Some(att) = params.get("attachment").and_then(serde_json::Value::as_str)
    {
        let mut parts = att.split('.');
        if let (Some(ws), Some(res), Some(_)) = (parts.next(), parts.next(), parts.next()) {
            tab_changes.document(ws, res);
            recorded = true;
        }
    }
    if let Some(ws) = params.get("workspace").and_then(serde_json::Value::as_str) {
        tab_changes.workspace(ws);
        recorded = true;
    }
    if let Some(doc) = result
        .get("document")
        .or_else(|| result.get("id"))
        .and_then(serde_json::Value::as_str)
        && let Some((ws, res)) = split_plugin_doc_id(doc)
    {
        tab_changes.document(ws, res);
        recorded = true;
    }
    if matches!(method, "data.set" | "data.patch")
        && let Some(place) = params.get("place")
    {
        if place.as_str() == Some("account") {
            tab_changes.account();
            recorded = true;
        } else if let Some(ws) = place.get("workspace").and_then(serde_json::Value::as_str) {
            tab_changes.workspace(ws);
            recorded = true;
        } else if let Some(doc) = place
            .get("document")
            .or_else(|| place.get("type_document"))
            .and_then(serde_json::Value::as_str)
            && let Some((ws, res)) = split_plugin_doc_id(doc)
        {
            tab_changes.document(ws, res);
            recorded = true;
        }
    }
    if !recorded {
        for ws in scope_workspaces {
            tab_changes.workspace(ws.clone());
        }
        tab_changes.account();
    }
}
