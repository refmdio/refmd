//! Web transport for the built-in Git synchronization feature.
//!
//! Routes workspace document/data calls through the engine worker and spawns
//! the on-demand `git-transport-worker` (zero-knowledge `/api/git-relay`) ONLY
//! when Git sync is actually used.

use std::cell::RefCell;
use std::rc::Rc;

use refmd_git::GitError;
use refmd_git::host::{
    HostFuture, HttpRequest, HttpResponse, SshExecRequest, SshExecResponse, SshKeygenResult,
};
use serde_json::Value;

use crate::shared::git_sync::{GIT_SYNC_DATA_KEY, GitSyncTransport};
use crate::shared::model::ItemId;
use crate::web::backend::Transport;
use crate::web::git_relay::GitTransportClient;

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
            .map_err(|err| GitError::from_transport_code(err.code, &err.message))?;
        *relay.borrow_mut() = Some(started.clone());
        Ok(started)
    }
}

impl<T: Transport> GitSyncTransport for WebGitTransport<T> {
    fn engine_call<'a>(&'a mut self, method: &'static str, params: Value) -> HostFuture<'a, Value> {
        let transport = self.transport.clone();
        let workspace = self.workspace.clone();
        Box::pin(async move {
            let call = refmd_model::Call::PluginHost {
                plugin: GIT_SYNC_DATA_KEY.to_owned(),
                types: Vec::new(),
                workspaces: vec![workspace],
                reads: true,
                writes: true,
                writes_comments: false,
                personal: false,
                context: Vec::new(),
                method: method.to_owned(),
                params: params.to_string(),
            };
            match transport.call(call).await {
                Ok(refmd_model::Reply::PluginHost { response, .. }) => {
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
        let params = request.to_rpc_json();
        Box::pin(async move {
            let client = Self::ensure_relay(&relay).await?;
            let value = client
                .https_fetch(&params)
                .await
                .map_err(|err| GitError::from_transport_code(err.code, &err.message))?;
            HttpResponse::from_rpc_json(&value)
        })
    }

    fn ssh_exec<'a>(&'a mut self, request: &'a SshExecRequest) -> HostFuture<'a, SshExecResponse> {
        let relay = self.relay.clone();
        let params = request.to_rpc_json();
        Box::pin(async move {
            let client = Self::ensure_relay(&relay).await?;
            let value = client
                .ssh_exec(&params)
                .await
                .map_err(|err| GitError::from_transport_code(err.code, &err.message))?;
            SshExecResponse::from_rpc_json(&value)
        })
    }

    fn ssh_keygen<'a>(
        &'a mut self,
        algorithm: &'a str,
        comment: &'a str,
    ) -> HostFuture<'a, SshKeygenResult> {
        let relay = self.relay.clone();
        let params = SshKeygenResult::request_json(algorithm, comment);
        Box::pin(async move {
            let client = Self::ensure_relay(&relay).await?;
            let value = client
                .ssh_keygen(&params)
                .await
                .map_err(|err| GitError::from_transport_code(err.code, &err.message))?;
            Ok(SshKeygenResult::from_rpc_json(&value))
        })
    }
}
