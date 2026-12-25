//! Desktop transport for the built-in Git synchronization feature.
//!
//! Reads and writes workspace documents/data directly through `Engine` and
//! runs HTTPS (`crate::desktop::fetch`) and direct PQC SSHv2
//! (`refmd_git_transport`) on a background thread so the GPUI interface stays
//! responsive.

use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::{Mutex, Weak};
#[cfg(not(test))]
use std::sync::{OnceLock, mpsc};

use base64ct::{Base64, Encoding as _};
use futures::channel::oneshot;
use refmd_engine::plugin_host::PluginScope;
use refmd_engine::session::http::{FetchRequest, MAX_FETCH_BODY as MAX_BODY, fetch};
use refmd_engine::{Engine, Id};
use refmd_git_sync::GitError;
use refmd_git_sync::host::{
    HostFuture, HttpRequest, HttpResponse, SshExecRequest, SshExecResponse, SshKeygenResult,
};
use serde_json::{Value, json};

use crate::shared::git_sync::{GIT_SYNC_DATA_KEY, GitSyncTransport};

#[cfg(not(test))]
type EngineJob = Box<dyn FnOnce() + Send + 'static>;

#[cfg(not(test))]
fn run_engine_job(job: EngineJob) {
    static WORKER: OnceLock<Mutex<mpsc::Sender<EngineJob>>> = OnceLock::new();
    let sender = WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<EngineJob>();
        std::thread::Builder::new()
            .name("refmd-git-engine".into())
            .spawn(move || {
                while let Ok(task) = rx.recv() {
                    task();
                }
            })
            .expect("spawn git engine worker");
        Mutex::new(tx)
    });
    let sent = sender
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .send(job);
    if let Err(mpsc::SendError(job)) = sent {
        std::thread::spawn(job);
    }
}

pub struct DesktopGitTransport {
    engine: Weak<Mutex<Engine>>,
    workspace: Id,
    on_write: Rc<dyn Fn()>,
}

impl DesktopGitTransport {
    pub fn new(engine: Weak<Mutex<Engine>>, workspace: Id, on_write: Rc<dyn Fn()>) -> Self {
        Self {
            engine,
            workspace,
            on_write,
        }
    }
}

impl GitSyncTransport for DesktopGitTransport {
    fn engine_call<'a>(&'a mut self, method: &'static str, params: Value) -> HostFuture<'a, Value> {
        let engine = self.engine.clone();
        let workspace = self.workspace;
        let on_write = self.on_write.clone();
        Box::pin(async move {
            let engine = engine
                .upgrade()
                .ok_or_else(|| GitError::Host("the account is closed".into()))?;
            #[cfg(test)]
            let answer = {
                let scope = PluginScope {
                    plugin: GIT_SYNC_DATA_KEY.to_owned(),
                    types: Vec::new(),
                    workspaces: BTreeSet::from([workspace]),
                    reads: true,
                    writes: true,
                    personal: false,
                    context: BTreeSet::new(),
                };
                engine
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .plugin_host_call(&scope, method, &params, super::backend::now())
                    .map_err(|err| GitError::from_transport_code(err.code, &err.message))?
            };
            #[cfg(not(test))]
            let answer = {
                #[cfg(feature = "perf-harness")]
                let guard = crate::perf::track::begin_async();
                let (tx, rx) = oneshot::channel();
                run_engine_job(Box::new(move || {
                    let scope = PluginScope {
                        plugin: GIT_SYNC_DATA_KEY.to_owned(),
                        types: Vec::new(),
                        workspaces: BTreeSet::from([workspace]),
                        reads: true,
                        writes: true,
                        personal: false,
                        context: BTreeSet::new(),
                    };
                    let outcome = engine
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .plugin_host_call(&scope, method, &params, super::backend::now())
                        .map_err(|err| GitError::from_transport_code(err.code, &err.message));
                    let _ = tx.send(outcome);
                }));
                #[cfg(feature = "perf-harness")]
                let _guard = guard;
                rx.await
                    .map_err(|_| GitError::Host("Git engine worker stopped".into()))??
            };
            if answer.wrote {
                (on_write)();
            }
            Ok(answer.value)
        })
    }

    fn fetch<'a>(&'a mut self, request: &'a HttpRequest) -> HostFuture<'a, HttpResponse> {
        let url_str = request.url.clone();
        let method = request.method.to_owned();
        let headers = request.headers.clone();
        let body = request.body.clone().unwrap_or_default();
        Box::pin(async move {
            let url: url::Url = url_str
                .parse()
                .map_err(|_| GitError::Host("not a valid URL".into()))?;
            if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
                return Err(GitError::Host(
                    "an https:// URL without user information".into(),
                ));
            }
            if body.len() > MAX_BODY {
                return Err(GitError::Host(
                    "the request body is larger than 64 MiB".into(),
                ));
            }
            let (tx, rx) = oneshot::channel();
            std::thread::spawn(move || {
                let res = refmd_engine::session::run_blocking(fetch(FetchRequest {
                    method,
                    url,
                    headers,
                    body,
                }))
                .map_err(|e| GitError::Host(e.to_string()))
                .and_then(|inner| inner.map_err(|e| GitError::Host(e.to_string())))
                .map(|resp| HttpResponse {
                    status: resp.status,
                    headers: resp.headers,
                    body: resp.body,
                });
                let _ = tx.send(res);
            });
            rx.await
                .map_err(|_| GitError::Host("Git HTTPS worker stopped".into()))?
        })
    }

    fn ssh_exec<'a>(&'a mut self, request: &'a SshExecRequest) -> HostFuture<'a, SshExecResponse> {
        let host = request.host.clone();
        let port = request.port;
        let payload = json!({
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
            use refmd_git_transport::TokioTcpByteStream;
            use refmd_git_transport::rpc::{
                parse_ssh_exec_request, transport_error_code_and_message,
            };
            use refmd_git_transport::ssh::ssh_git_exec;

            let map_err = |err| {
                let (code, msg) = transport_error_code_and_message(&err);
                GitError::from_transport_code(code, &msg)
            };
            let parsed = parse_ssh_exec_request(&payload, Some(MAX_BODY)).map_err(map_err)?;
            let (tx, rx) = oneshot::channel();
            std::thread::spawn(move || {
                let outcome = refmd_engine::session::run_blocking(async move {
                    let mut stream = TokioTcpByteStream::connect(&host, port).await?;
                    ssh_git_exec(&mut stream, &parsed.as_request()).await
                })
                .map_err(|e| GitError::Host(e.to_string()))
                .and_then(|inner| inner.map_err(map_err))
                .map(|resp| SshExecResponse {
                    stdout: resp.stdout,
                    stderr: resp.stderr,
                    exit_status: resp.exit_status,
                });
                let _ = tx.send(outcome);
            });
            rx.await
                .map_err(|_| GitError::Host("Git SSH worker stopped".into()))?
        })
    }

    fn ssh_keygen<'a>(
        &'a mut self,
        algorithm: &'a str,
        comment: &'a str,
    ) -> HostFuture<'a, SshKeygenResult> {
        let request = json!({
            "algorithm": algorithm,
            "comment": comment,
        });
        Box::pin(async move {
            let (tx, rx) = oneshot::channel();
            std::thread::spawn(move || {
                let outcome = refmd_git_transport::rpc::ssh_keygen_json(&request)
                    .map_err(|err| {
                        let (code, msg) =
                            refmd_git_transport::rpc::transport_error_code_and_message(&err);
                        GitError::from_transport_code(code, &msg)
                    })
                    .map(|v| SshKeygenResult {
                        algorithm: v["algorithm"].as_str().unwrap_or_default().to_owned(),
                        private_key: v["private_key"].as_str().unwrap_or_default().to_owned(),
                        public_key: v["public_key"].as_str().unwrap_or_default().to_owned(),
                        fingerprint: v["fingerprint"].as_str().unwrap_or_default().to_owned(),
                    });
                let _ = tx.send(outcome);
            });
            rx.await
                .map_err(|_| GitError::Host("SSH keygen worker stopped".into()))?
        })
    }
}
