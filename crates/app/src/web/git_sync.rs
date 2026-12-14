//! Web transport for the built-in Git synchronization feature.
//!
//! Routes workspace document/data calls through the engine worker and spawns
//! the on-demand `git-transport-worker` (zero-knowledge `/api/git-relay`) ONLY
//! when Git sync is actually used.

use std::cell::RefCell;
use std::rc::Rc;

use base64ct::{Base64, Encoding as _};
use refmd_git_sync::GitError;
use refmd_git_sync::host::{
    HostFuture, HttpRequest, HttpResponse, SshExecRequest, SshExecResponse, SshKeygenResult,
};
use serde_json::{Map, Value, json};

use crate::shared::git_sync::{GIT_SYNC_DATA_KEY, GitSyncTransport};
use crate::shared::model::ItemId;
use crate::web::git_relay::GitTransportClient;
use crate::web_backend::Transport;

pub type SharedGitRelay = Rc<RefCell<Option<Rc<GitTransportClient>>>>;

pub struct WebGitTransport<T: Transport> {
    transport: Rc<T>,
    workspace: String,
    relay: SharedGitRelay,
}

impl<T: Transport> WebGitTransport<T> {
    pub fn new(transport: Rc<T>, workspace: ItemId, relay: SharedGitRelay) -> Self {
        Self {
            transport,
            workspace: workspace.encode(),
            relay,
        }
    }

    async fn ensure_relay(relay: &SharedGitRelay) -> Result<Rc<GitTransportClient>, GitError> {
        if let Some(existing) = relay.borrow().clone() {
            return Ok(existing);
        }
        let started = GitTransportClient::start()
            .await
            .map_err(|err| GitError::from_transport_code(&err.code, &err.message))?;
        *relay.borrow_mut() = Some(started.clone());
        Ok(started)
    }
}

impl<T: Transport> GitSyncTransport for WebGitTransport<T> {
    fn engine_call<'a>(
        &'a mut self,
        method: &'static str,
        params: Value,
    ) -> HostFuture<'a, Value> {
        let transport = self.transport.clone();
        let workspace = self.workspace.clone();
        Box::pin(async move {
            let call = refmd_web_api::Call::PluginHost {
                plugin: GIT_SYNC_DATA_KEY.to_owned(),
                types: Vec::new(),
                workspaces: vec![workspace],
                reads: true,
                writes: true,
                personal: false,
                context: Vec::new(),
                method: method.to_owned(),
                params: params.to_string(),
            };
            match transport.call(call).await {
                Ok(refmd_web_api::Reply::PluginHost { response, .. }) => {
                    let parsed: Value = serde_json::from_str(&response).unwrap_or(Value::Null);
                    if let Some(result) = parsed.get("result") {
                        return Ok(result.clone());
                    }
                    let code = parsed["error"]["code"].as_str().unwrap_or("failed");
                    let msg = parsed["error"]["message"]
                        .as_str()
                        .unwrap_or("engine host error");
                    Err(GitError::from_transport_code(code, msg))
                }
                Ok(_) => Err(GitError::Host("unexpected engine reply".into())),
                Err(err) => Err(GitError::Host(err)),
            }
        })
    }

    fn fetch<'a>(&'a mut self, request: &'a HttpRequest) -> HostFuture<'a, HttpResponse> {
        let relay = self.relay.clone();
        let headers: Map<String, Value> = request
            .headers
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();
        let params = json!({
            "url": request.url,
            "method": request.method,
            "headers": headers,
            "body": request.body.as_ref().map(|b| Base64::encode_string(b)),
        });
        Box::pin(async move {
            let client = Self::ensure_relay(&relay).await?;
            let value = client
                .https_fetch(&params)
                .await
                .map_err(|err| GitError::from_transport_code(&err.code, &err.message))?;
            let status = value["status"].as_u64().unwrap_or(0) as u16;
            let mut resp_headers = Vec::new();
            if let Some(obj) = value["headers"].as_object() {
                for (k, v) in obj {
                    if let Some(s) = v.as_str() {
                        resp_headers.push((k.clone(), s.to_owned()));
                    }
                }
            } else if let Some(arr) = value["headers"].as_array() {
                for pair in arr {
                    if let (Some(k), Some(v)) = (pair[0].as_str(), pair[1].as_str()) {
                        resp_headers.push((k.to_owned(), v.to_owned()));
                    }
                }
            }
            let body = match value["body"].as_str() {
                Some(b64) if !b64.is_empty() => Base64::decode_vec(b64)
                    .map_err(|_| GitError::Host("invalid response body base64".into()))?,
                _ => Vec::new(),
            };
            Ok(HttpResponse {
                status,
                headers: resp_headers,
                body,
            })
        })
    }

    fn ssh_exec<'a>(&'a mut self, request: &'a SshExecRequest) -> HostFuture<'a, SshExecResponse> {
        let relay = self.relay.clone();
        let params = json!({
            "host": request.host,
            "port": request.port,
            "username": request.username,
            "private_key": request.private_key,
            "expected_host_fingerprint": request.expected_host_fingerprint,
            "service": request.service,
            "repo_path": request.repo_path,
            "protocol_v2": request.protocol_v2,
            "stdin": (!request.stdin.is_empty()).then(|| Base64::encode_string(&request.stdin)),
        });
        Box::pin(async move {
            let client = Self::ensure_relay(&relay).await?;
            let value = client
                .ssh_exec(&params)
                .await
                .map_err(|err| GitError::from_transport_code(&err.code, &err.message))?;
            let stdout = match value["stdout"].as_str() {
                Some(b64) if !b64.is_empty() => Base64::decode_vec(b64)
                    .map_err(|_| GitError::Host("invalid SSH stdout base64".into()))?,
                _ => Vec::new(),
            };
            let stderr = value["stderr"].as_str().unwrap_or_default().to_owned();
            let exit_status = value["exit_status"].as_u64().unwrap_or(0) as u32;
            Ok(SshExecResponse {
                stdout,
                stderr,
                exit_status,
            })
        })
    }

    fn ssh_keygen<'a>(
        &'a mut self,
        algorithm: &'a str,
        comment: &'a str,
    ) -> HostFuture<'a, SshKeygenResult> {
        let relay = self.relay.clone();
        let params = json!({
            "algorithm": algorithm,
            "comment": comment,
        });
        Box::pin(async move {
            let client = Self::ensure_relay(&relay).await?;
            let value = client
                .ssh_keygen(&params)
                .await
                .map_err(|err| GitError::from_transport_code(&err.code, &err.message))?;
            Ok(SshKeygenResult {
                algorithm: value["algorithm"].as_str().unwrap_or_default().to_owned(),
                private_key: value["private_key"].as_str().unwrap_or_default().to_owned(),
                public_key: value["public_key"].as_str().unwrap_or_default().to_owned(),
                fingerprint: value["fingerprint"].as_str().unwrap_or_default().to_owned(),
            })
        })
    }
}
