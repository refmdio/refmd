//! Shared in-memory `Host` test doubles and synchronous future runner for
//! `refmd-git` unit, protocol, and fuzz tests.

use std::collections::{BTreeMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll, Waker};

use serde_json::Value;

use crate::error::GitError;
use crate::host::{
    DocumentInfo, FolderInfo, Host, HostFuture, HttpRequest, HttpResponse, SshExecRequest,
    SshExecResponse,
};

/// Polls an immediately-ready in-memory test future to completion.
pub fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = std::pin::pin!(future);
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    match Pin::as_mut(&mut future).poll(&mut cx) {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("in-memory test future unexpectedly yielded Pending"),
    }
}

/// Minimal [`Host`] implementation that leaves every optional default trait
/// method (`ssh_exec`, `ssh_keygen`, `time_offset_minutes`) unoverridden.
#[derive(Default)]
pub struct NoopHost;

impl Host for NoopHost {
    fn documents<'a>(&'a mut self, _: Option<&'a str>) -> HostFuture<'a, Vec<DocumentInfo>> {
        Box::pin(async { Ok(Vec::new()) })
    }

    fn document_text<'a>(&'a mut self, _: &'a str) -> HostFuture<'a, String> {
        Box::pin(async { Ok(String::new()) })
    }

    fn folders<'a>(&'a mut self, _: &'a str) -> HostFuture<'a, Option<Vec<FolderInfo>>> {
        Box::pin(async { Ok(None) })
    }

    fn create_folder<'a>(
        &'a mut self,
        _: &'a str,
        _: Option<&'a str>,
        _: &'a str,
    ) -> HostFuture<'a, String> {
        Box::pin(async { Ok(String::new()) })
    }

    fn create_document<'a>(
        &'a mut self,
        _: &'a str,
        _: Option<&'a str>,
        _: &'a str,
        _: &'a str,
    ) -> HostFuture<'a, String> {
        Box::pin(async { Ok(String::new()) })
    }

    fn edit_document<'a>(
        &'a mut self,
        _: &'a str,
        _: usize,
        _: usize,
        _: &'a str,
    ) -> HostFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn data_get<'a>(&'a mut self, _: &'a str) -> HostFuture<'a, Value> {
        Box::pin(async { Ok(Value::Null) })
    }

    fn data_set<'a>(&'a mut self, _: &'a str, _: &'a Value) -> HostFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn fetch<'a>(&'a mut self, _: &'a HttpRequest) -> HostFuture<'a, HttpResponse> {
        Box::pin(async { Err(GitError::Http(500)) })
    }

    fn credential<'a>(&'a mut self, _: &'a str) -> HostFuture<'a, Option<String>> {
        Box::pin(async { Ok(None) })
    }

    fn set_credential<'a>(&'a mut self, _: &'a str, _: Option<&'a str>) -> HostFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn notify<'a>(&'a mut self, _: &'a str, _: &'a str) -> HostFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn now(&mut self) -> Option<i64> {
        None
    }
}

/// Configurable in-memory [`Host`] stub supporting workspace document/folder
/// fixtures and scripted HTTP/SSH response payloads.
pub struct StubHost {
    pub docs: Vec<DocumentInfo>,
    pub folders: Option<Vec<FolderInfo>>,
    pub texts: BTreeMap<String, String>,
    pub responses: VecDeque<Vec<u8>>,
    pub now_ts: Option<i64>,
}

impl Default for StubHost {
    fn default() -> Self {
        Self {
            docs: Vec::new(),
            folders: None,
            texts: BTreeMap::new(),
            responses: VecDeque::new(),
            now_ts: Some(1),
        }
    }
}

impl StubHost {
    /// Creates a [`StubHost`] that serves `responses` sequentially from
    /// [`Host::fetch`] and [`Host::ssh_exec`].
    pub fn with_responses(responses: Vec<Vec<u8>>) -> Self {
        Self {
            responses: responses.into(),
            ..Self::default()
        }
    }

    fn next_body(&mut self) -> Vec<u8> {
        self.responses.pop_front().unwrap_or_default()
    }
}

impl Host for StubHost {
    fn documents<'a>(
        &'a mut self,
        _workspace: Option<&'a str>,
    ) -> HostFuture<'a, Vec<DocumentInfo>> {
        let docs = self.docs.clone();
        Box::pin(async move { Ok(docs) })
    }

    fn document_text<'a>(&'a mut self, document: &'a str) -> HostFuture<'a, String> {
        let text = self.texts.get(document).cloned().unwrap_or_default();
        Box::pin(async move { Ok(text) })
    }

    fn folders<'a>(&'a mut self, _workspace: &'a str) -> HostFuture<'a, Option<Vec<FolderInfo>>> {
        let folders = self.folders.clone();
        Box::pin(async move { Ok(folders) })
    }

    fn create_folder<'a>(
        &'a mut self,
        _: &'a str,
        _: Option<&'a str>,
        _: &'a str,
    ) -> HostFuture<'a, String> {
        Box::pin(async { Ok(String::new()) })
    }

    fn create_document<'a>(
        &'a mut self,
        _: &'a str,
        _: Option<&'a str>,
        _: &'a str,
        _: &'a str,
    ) -> HostFuture<'a, String> {
        Box::pin(async { Ok(String::new()) })
    }

    fn edit_document<'a>(
        &'a mut self,
        _: &'a str,
        _: usize,
        _: usize,
        _: &'a str,
    ) -> HostFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn data_get<'a>(&'a mut self, _: &'a str) -> HostFuture<'a, Value> {
        Box::pin(async { Ok(Value::Null) })
    }

    fn data_set<'a>(&'a mut self, _: &'a str, _: &'a Value) -> HostFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn fetch<'a>(&'a mut self, _: &'a HttpRequest) -> HostFuture<'a, HttpResponse> {
        let body = self.next_body();
        Box::pin(async move {
            Ok(HttpResponse {
                status: 200,
                headers: Vec::new(),
                body,
            })
        })
    }

    fn ssh_exec<'a>(&'a mut self, _: &'a SshExecRequest) -> HostFuture<'a, SshExecResponse> {
        let stdout = self.next_body();
        Box::pin(async move {
            Ok(SshExecResponse {
                stdout,
                stderr: String::new(),
                exit_status: 0,
            })
        })
    }

    fn credential<'a>(&'a mut self, _: &'a str) -> HostFuture<'a, Option<String>> {
        Box::pin(async { Ok(None) })
    }

    fn set_credential<'a>(&'a mut self, _: &'a str, _: Option<&'a str>) -> HostFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn notify<'a>(&'a mut self, _: &'a str, _: &'a str) -> HostFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn now(&mut self) -> Option<i64> {
        self.now_ts
    }
}
