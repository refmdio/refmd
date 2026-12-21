//! Platform transport trait ([`GitSyncTransport`]) and [`AppGitHost`] adapter.

use refmd_git_sync::GitError;
use refmd_git_sync::host::{
    DocumentInfo, FolderInfo, Host, HostFuture, HttpRequest, HttpResponse, SshExecRequest,
    SshExecResponse, SshKeygenResult,
};
use serde_json::{Value, json};

use crate::shared::text::{local_offset_minutes, now_secs};

pub trait GitSyncTransport: 'static {
    fn engine_call<'a>(&'a mut self, method: &'static str, params: Value) -> HostFuture<'a, Value>;

    fn fetch<'a>(&'a mut self, request: &'a HttpRequest) -> HostFuture<'a, HttpResponse>;

    fn ssh_exec<'a>(&'a mut self, request: &'a SshExecRequest) -> HostFuture<'a, SshExecResponse>;

    fn ssh_keygen<'a>(
        &'a mut self,
        algorithm: &'a str,
        comment: &'a str,
    ) -> HostFuture<'a, SshKeygenResult>;

    fn notify(&mut self, _title: &str, _body: &str) {}
}

/// Shared [`refmd_git_sync::Host`] implementation delegating storage and
/// network calls to a platform [`GitSyncTransport`].
pub struct AppGitHost<T: GitSyncTransport>(pub T);

impl<T: GitSyncTransport> Host for AppGitHost<T> {
    fn documents<'a>(
        &'a mut self,
        workspace: Option<&'a str>,
    ) -> HostFuture<'a, Vec<DocumentInfo>> {
        let params = match workspace {
            Some(ws) => json!({ "workspace": ws }),
            None => json!({}),
        };
        Box::pin(async move {
            let value = self.0.engine_call("documents.list", params).await?;
            serde_json::from_value(value).map_err(|e| GitError::Host(e.to_string()))
        })
    }

    fn document_text<'a>(&'a mut self, document: &'a str) -> HostFuture<'a, String> {
        let params = json!({ "document": document });
        Box::pin(async move {
            let value = self.0.engine_call("document.get", params).await?;
            Ok(value["text"].as_str().unwrap_or_default().to_owned())
        })
    }

    fn folders<'a>(&'a mut self, workspace: &'a str) -> HostFuture<'a, Option<Vec<FolderInfo>>> {
        let params = json!({ "workspace": workspace });
        Box::pin(async move {
            match self.0.engine_call("folders.list", params).await {
                Ok(value) => serde_json::from_value(value)
                    .map(Some)
                    .map_err(|e| GitError::Host(e.to_string())),
                Err(GitError::Unsupported(_)) => Ok(None),
                Err(err) => Err(err),
            }
        })
    }

    fn create_folder<'a>(
        &'a mut self,
        workspace: &'a str,
        parent: Option<&'a str>,
        title: &'a str,
    ) -> HostFuture<'a, String> {
        let params = json!({
            "workspace": workspace,
            "title": title,
            "parent": parent,
        });
        Box::pin(async move {
            let value = self.0.engine_call("folder.create", params).await?;
            value["folder"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| GitError::Host("folder.create missing folder id".into()))
        })
    }

    fn create_document<'a>(
        &'a mut self,
        workspace: &'a str,
        parent: Option<&'a str>,
        title: &'a str,
        text: &'a str,
    ) -> HostFuture<'a, String> {
        let params = json!({
            "workspace": workspace,
            "title": title,
            "parent": parent,
            "text": text,
        });
        Box::pin(async move {
            let value = self.0.engine_call("document.create", params).await?;
            value["document"]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| GitError::Host("document.create missing document id".into()))
        })
    }

    fn edit_document<'a>(
        &'a mut self,
        document: &'a str,
        start: usize,
        end: usize,
        insert: &'a str,
    ) -> HostFuture<'a, ()> {
        let params = json!({
            "document": document,
            "start": start,
            "end": end,
            "insert": insert,
        });
        Box::pin(async move {
            let _ = self.0.engine_call("document.edit", params).await?;
            Ok(())
        })
    }

    fn data_get<'a>(&'a mut self, workspace: &'a str) -> HostFuture<'a, Value> {
        let params = json!({ "place": { "workspace": workspace } });
        Box::pin(async move { self.0.engine_call("data.get", params).await })
    }

    fn data_set<'a>(&'a mut self, workspace: &'a str, value: &'a Value) -> HostFuture<'a, ()> {
        let params = json!({
            "place": { "workspace": workspace },
            "value": value,
        });
        Box::pin(async move {
            let _ = self.0.engine_call("data.set", params).await?;
            Ok(())
        })
    }

    fn fetch<'a>(&'a mut self, request: &'a HttpRequest) -> HostFuture<'a, HttpResponse> {
        self.0.fetch(request)
    }

    fn ssh_exec<'a>(&'a mut self, request: &'a SshExecRequest) -> HostFuture<'a, SshExecResponse> {
        self.0.ssh_exec(request)
    }

    fn ssh_keygen<'a>(
        &'a mut self,
        algorithm: &'a str,
        comment: &'a str,
    ) -> HostFuture<'a, SshKeygenResult> {
        self.0.ssh_keygen(algorithm, comment)
    }

    fn credential<'a>(&'a mut self, name: &'a str) -> HostFuture<'a, Option<String>> {
        let params = json!({ "name": name });
        Box::pin(async move {
            let value = self.0.engine_call("credentials.get", params).await?;
            Ok(value.as_str().map(str::to_owned))
        })
    }

    fn set_credential<'a>(
        &'a mut self,
        name: &'a str,
        value: Option<&'a str>,
    ) -> HostFuture<'a, ()> {
        let params = json!({ "name": name, "value": value });
        Box::pin(async move {
            let _ = self.0.engine_call("credentials.set", params).await?;
            Ok(())
        })
    }

    fn notify<'a>(&'a mut self, title: &'a str, body: &'a str) -> HostFuture<'a, ()> {
        self.0.notify(title, body);
        Box::pin(async { Ok(()) })
    }

    fn now(&mut self) -> Option<i64> {
        Some(now_secs())
    }

    fn time_offset_minutes(&mut self) -> i64 {
        local_offset_minutes(now_secs().saturating_mul(1000))
    }
}
