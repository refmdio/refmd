//! Live end-to-end smoke test exercising the compiled `refmd-plugin-git.wasm`
//! through a running local RefMD Phoenix zero-knowledge Git relay against a
//! real GitHub repository over BOTH:
//!   1. HTTPS + PAT (TLS 1.3 `X25519MLKEM768` + `webpki-roots` over WS relay)
//!   2. SSH + P-384 Deploy Key (PQC SSHv2 + TOFU GitHub host key over WS relay)
//!
//! Marked `#[ignore]` so regular offline `cargo test` never hits the network.
//! Run manually with:
//!   REFMD_LIVE_RELAY_URL=http://127.0.0.1:4040 \
//!   REFMD_LIVE_COOKIE_FILE=/tmp/refmd_dev_cookie.txt \
//!   REFMD_LIVE_GITHUB_REPO=MuNeNiCK/refmd-git-relay-e2e-test \
//!   cargo test -p refmd-plugins --test git_live_github_relay -- --ignored --nocapture

use std::collections::BTreeMap;
use std::process::Command;
use std::time::Duration;

use base64ct::{Base64, Encoding};
use futures::{SinkExt as _, StreamExt as _};
use refmd_git_transport::ssh::{GitSshService, SshGitExecRequest, ssh_git_exec};
use refmd_git_transport::ssh_keys::{SshKeyKind, SshKeyPair};
use refmd_git_transport::tls_http::{TlsHttpRequest, default_tls_config, https_request};
use refmd_git_transport::{ByteStream, LocalFuture, TransportError};
use refmd_plugins::PluginError;
use refmd_plugins::capability::{Capability, Grants};
use refmd_plugins::dispatch::Services;
use refmd_plugins::native::{Instance, Runtime};
use serde_json::{Value, json};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

const WORKSPACE: &str = "live-ws";

struct WsByteStream {
    ws: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
}

impl WsByteStream {
    async fn connect(ws_url: &str, token: &str) -> Result<Self, TransportError> {
        let mut req = ws_url
            .into_client_request()
            .map_err(|e| TransportError::Io(e.to_string()))?;
        let subproto = format!("refmd-git-relay.{token}");
        req.headers_mut().insert(
            "Sec-WebSocket-Protocol",
            subproto
                .parse()
                .map_err(|e| TransportError::InvalidInput(format!("{e}")))?,
        );
        let (ws, _resp) = tokio_tungstenite::connect_async(req)
            .await
            .map_err(|e| TransportError::Io(format!("WS connect failed: {e}")))?;
        Ok(Self { ws })
    }
}

impl ByteStream for WsByteStream {
    fn read_chunk(&mut self) -> LocalFuture<'_, Result<Option<Vec<u8>>, TransportError>> {
        Box::pin(async move {
            loop {
                match self.ws.next().await {
                    Some(Ok(Message::Binary(bytes))) if !bytes.is_empty() => {
                        return Ok(Some(bytes.to_vec()));
                    }
                    Some(Ok(Message::Close(_))) | None => return Ok(None),
                    Some(Ok(_)) => continue,
                    Some(Err(e)) => return Err(TransportError::Io(e.to_string())),
                }
            }
        })
    }

    fn write_all<'a>(&'a mut self, data: &'a [u8]) -> LocalFuture<'a, Result<(), TransportError>> {
        Box::pin(async move {
            for chunk in data.chunks(256 * 1024) {
                self.ws
                    .send(Message::Binary(chunk.to_vec().into()))
                    .await
                    .map_err(|e| TransportError::Io(e.to_string()))?;
            }
            Ok(())
        })
    }

    fn close(&mut self) -> LocalFuture<'_, Result<(), TransportError>> {
        Box::pin(async move {
            let _ = self.ws.close(None).await;
            Ok(())
        })
    }
}

struct LiveRelayHost {
    relay_base: String,
    cookie_file: String,
    documents: BTreeMap<String, (String, String)>, // id -> (title, text)
    next_doc: u32,
    data: Value,
    credentials: BTreeMap<String, String>,
    last_kex: Option<String>,
}

impl LiveRelayHost {
    fn new(relay_base: String, cookie_file: String) -> Self {
        Self {
            relay_base,
            cookie_file,
            documents: BTreeMap::new(),
            next_doc: 1,
            data: Value::Null,
            credentials: BTreeMap::new(),
            last_kex: None,
        }
    }

    fn add_doc(&mut self, title: &str, text: &str) {
        let id = format!("doc-{}", self.next_doc);
        self.next_doc += 1;
        self.documents
            .insert(id, (title.to_owned(), text.to_owned()));
    }

    fn request_relay_token(
        &self,
        host: &str,
        port: u16,
        proto: &str,
    ) -> Result<(String, String), PluginError> {
        let body = json!({ "host": host, "port": port, "proto": proto }).to_string();
        let out = Command::new("curl")
            .args([
                "-sS",
                "-b",
                &self.cookie_file,
                "-X",
                "POST",
                "-H",
                "Content-Type: application/json",
                "-H",
                "Accept: application/json",
                "-d",
                &body,
                &format!("{}/api/git-relay/token", self.relay_base),
            ])
            .output()
            .map_err(|e| PluginError::failed(e.to_string()))?;
        let val: Value = serde_json::from_slice(&out.stdout)
            .map_err(|e| PluginError::failed(format!("bad relay token JSON: {e}")))?;
        let url = val["url"]
            .as_str()
            .ok_or_else(|| PluginError::failed(format!("relay token error: {val}")))?
            .to_owned();
        let token = val["token"]
            .as_str()
            .ok_or_else(|| PluginError::failed(format!("relay token error: {val}")))?
            .to_owned();
        Ok((url, token))
    }
}

impl Services for LiveRelayHost {
    fn engine(&mut self, method: &str, params: &Value) -> Result<Value, PluginError> {
        match method {
            "documents.list" => Ok(Value::Array(
                self.documents
                    .iter()
                    .map(|(id, (title, _))| {
                        json!({
                            "workspace": WORKSPACE,
                            "document": id,
                            "path": title,
                            "title": title,
                            "type": "",
                        })
                    })
                    .collect(),
            )),
            "document.get" => {
                let id = params["document"].as_str().unwrap_or_default();
                let (title, text) = self
                    .documents
                    .get(id)
                    .ok_or_else(|| PluginError::new("not_found", id))?;
                Ok(json!({ "workspace": WORKSPACE, "document": id, "title": title, "text": text }))
            }
            "document.create" => {
                let id = format!("doc-{}", self.next_doc);
                self.next_doc += 1;
                let title = params["title"].as_str().unwrap_or("Untitled").to_owned();
                let text = params["text"].as_str().unwrap_or_default().to_owned();
                self.documents.insert(id.clone(), (title.clone(), text));
                Ok(json!({ "workspace": WORKSPACE, "document": id, "title": title }))
            }
            "document.edit" => {
                let id = params["document"].as_str().unwrap_or_default();
                let (_, text) = self
                    .documents
                    .get_mut(id)
                    .ok_or_else(|| PluginError::new("not_found", id))?;
                let start = params["start"].as_u64().unwrap_or(0) as usize;
                let end = params["end"].as_u64().unwrap_or(text.len() as u64) as usize;
                let insert = params["insert"].as_str().unwrap_or_default();
                text.replace_range(start..end, insert);
                Ok(Value::Null)
            }
            "folders.list" => Ok(json!([])),
            "data.get" => Ok(self.data.clone()),
            "data.set" => {
                self.data = params["value"].clone();
                Ok(Value::Null)
            }
            "credentials.get" => {
                let name = params["name"].as_str().unwrap_or_default();
                Ok(self
                    .credentials
                    .get(name)
                    .map(|v| Value::String(v.clone()))
                    .unwrap_or(Value::Null))
            }
            "credentials.set" => {
                let name = params["name"].as_str().unwrap_or_default().to_owned();
                match params["value"].as_str() {
                    Some(v) => {
                        self.credentials.insert(name, v.to_owned());
                    }
                    None => {
                        self.credentials.remove(&name);
                    }
                }
                Ok(Value::Null)
            }
            other => Err(PluginError::new("not_found", other)),
        }
    }

    fn fetch(&mut self, request: &Value) -> Result<Value, PluginError> {
        let raw_url = request["url"].as_str().unwrap_or_default();
        let parsed = url::Url::parse(raw_url).map_err(|e| PluginError::invalid(e.to_string()))?;
        let host = parsed.host_str().unwrap_or_default().to_owned();
        let port = parsed.port().unwrap_or(443);
        let mut path_and_query = parsed.path().to_owned();
        if let Some(q) = parsed.query() {
            path_and_query.push('?');
            path_and_query.push_str(q);
        }
        let method = request["method"].as_str().unwrap_or("GET").to_owned();
        let headers: Vec<(String, String)> = request["headers"]
            .as_object()
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned())))
                    .collect()
            })
            .unwrap_or_default();
        let body = match request["body"].as_str() {
            Some(b64) if !b64.is_empty() => {
                Base64::decode_vec(b64).map_err(|_| PluginError::invalid("invalid base64"))?
            }
            _ => Vec::new(),
        };

        let (ws_url, token) = self.request_relay_token(&host, port, "tls")?;
        let tls_cfg = default_tls_config().map_err(|e| PluginError::failed(e.to_string()))?;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let resp = rt
            .block_on(async move {
                let mut ws = WsByteStream::connect(&ws_url, &token).await?;
                https_request(
                    &mut ws,
                    &TlsHttpRequest {
                        method,
                        host,
                        port,
                        path_and_query,
                        headers,
                        body,
                    },
                    tls_cfg,
                )
                .await
            })
            .map_err(|e| PluginError::failed(e.to_string()))?;

        let mut hdrs = serde_json::Map::new();
        for (k, v) in resp.headers {
            hdrs.insert(k, Value::String(v));
        }
        Ok(json!({
            "status": resp.status,
            "headers": hdrs,
            "body": Base64::encode_string(&resp.body),
        }))
    }

    fn ssh_exec(&mut self, request: &Value) -> Result<Value, PluginError> {
        let host = request["host"].as_str().unwrap_or_default().to_owned();
        let port = request["port"].as_u64().unwrap_or(22) as u16;
        let username = request["username"].as_str().unwrap_or("git").to_owned();
        let key = SshKeyPair::parse_openssh_private_key(
            request["private_key"].as_str().unwrap_or_default(),
        )
        .map_err(|e| PluginError::invalid(e.to_string()))?;
        let expected_fp = request["expected_host_fingerprint"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned);
        let service = GitSshService::from_name(request["service"].as_str().unwrap_or_default())
            .ok_or_else(|| PluginError::invalid("invalid service"))?;
        let repo_path = request["repo_path"].as_str().unwrap_or_default().to_owned();
        let protocol_v2 = request["protocol_v2"].as_bool().unwrap_or(true);
        let stdin = match request["stdin"].as_str() {
            Some(b64) if !b64.is_empty() => {
                Base64::decode_vec(b64).map_err(|_| PluginError::invalid("invalid base64"))?
            }
            _ => Vec::new(),
        };

        let (ws_url, token) = self.request_relay_token(&host, port, "ssh")?;
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        match rt.block_on(async move {
            let mut ws = WsByteStream::connect(&ws_url, &token).await?;
            ssh_git_exec(
                &mut ws,
                &SshGitExecRequest {
                    username: &username,
                    key: &key,
                    expected_host_fingerprint: expected_fp.as_deref(),
                    service,
                    repo_path: &repo_path,
                    protocol_v2,
                    stdin: &stdin,
                },
            )
            .await
        }) {
            Ok(resp) => {
                self.last_kex = Some(resp.kex_algorithm.clone());
                Ok(json!({
                    "stdout": Base64::encode_string(&resp.stdout),
                    "stderr": resp.stderr,
                    "exit_status": resp.exit_status,
                    "host_key_algorithm": resp.host_key_algorithm,
                    "host_key_fingerprint": resp.host_key_fingerprint,
                    "kex_algorithm": resp.kex_algorithm,
                }))
            }
            Err(TransportError::UntrustedHostKey {
                algorithm,
                fingerprint,
                well_known_host,
            }) => Err(PluginError::new(
                "untrusted_host_key",
                json!({
                    "algorithm": algorithm,
                    "fingerprint": fingerprint,
                    "well_known_host": well_known_host,
                })
                .to_string(),
            )),
            Err(TransportError::AuthFailed(msg)) => Err(PluginError::new("auth_failed", msg)),
            Err(err) => Err(PluginError::failed(err.to_string())),
        }
    }

    fn ssh_keygen(&mut self, request: &Value) -> Result<Value, PluginError> {
        let kind = request["algorithm"]
            .as_str()
            .and_then(SshKeyKind::from_name)
            .unwrap_or(SshKeyKind::EcdsaP384);
        let comment = request["comment"].as_str().unwrap_or("refmd");
        let generated = SshKeyPair::generate(kind, comment)
            .and_then(|p| p.to_generated())
            .map_err(|e| PluginError::failed(e.to_string()))?;
        Ok(json!({
            "algorithm": generated.algorithm,
            "private_key": generated.private_key_openssh,
            "public_key": generated.public_key_openssh,
            "fingerprint": generated.fingerprint,
        }))
    }

    fn notify(&mut self, _plugin: &str, _message: &Value) -> Result<Value, PluginError> {
        Ok(Value::Null)
    }
}

#[test]
#[ignore]
fn live_github_push_and_pull_over_dev_phoenix_relay_https_and_ssh() {
    let relay_base =
        std::env::var("REFMD_LIVE_RELAY_URL").unwrap_or_else(|_| "http://127.0.0.1:4040".into());
    let cookie_file = std::env::var("REFMD_LIVE_COOKIE_FILE")
        .unwrap_or_else(|_| "/tmp/refmd_dev_cookie.txt".into());
    let repo = std::env::var("REFMD_LIVE_GITHUB_REPO")
        .unwrap_or_else(|_| "MuNeNiCK/refmd-git-relay-e2e-test".into());
    let pat = String::from_utf8(
        Command::new("gh")
            .args(["auth", "token"])
            .output()
            .expect("gh auth token")
            .stdout,
    )
    .unwrap()
    .trim()
    .to_owned();
    assert!(!pat.is_empty(), "gh auth token returned empty");

    let wasm_path = format!(
        "{}/../../plugins/target/wasm32-unknown-unknown/release/refmd_plugin_git.wasm",
        env!("CARGO_MANIFEST_DIR")
    );
    let module = std::fs::read(&wasm_path).expect("build refmd-plugin-git.wasm first");
    let runtime = Box::leak(Box::new(Runtime::new().unwrap()));
    let plugin = Box::leak(Box::new(runtime.load(&module).unwrap()));
    let grants = Grants(
        [
            Capability::ReadDocuments,
            Capability::WriteDocuments,
            Capability::Credentials,
            Capability::Notifications,
            Capability::Network("https://github.com".into()),
            Capability::Network("ssh://github.com".into()),
        ]
        .into(),
    );

    let limit = Duration::from_secs(60);

    // --------------------------------------------------------- 1) LIVE HTTPS + PAT via WS relay
    {
        let mut instance = Instance::new(
            runtime,
            plugin,
            grants.clone(),
            LiveRelayHost::new(relay_base.clone(), cookie_file.clone()),
        )
        .unwrap();
        instance
            .request(
                "plugin.activate",
                json!({ "settings": { "author_name": "RefMD Live Test", "author_email": "refmd@localhost" }, "language": "en" }),
                vec![],
                limit,
            )
            .unwrap();
        instance
            .request(
                "command.run",
                json!({ "command": "git.configure", "workspace": WORKSPACE }),
                vec![],
                limit,
            )
            .unwrap();
        let https_url = format!("https://github.com/{repo}.git");
        for (target, value) in [
            ("url", https_url.as_str()),
            ("branch", "main"),
            ("username", "x-access-token"),
            ("secret", pat.as_str()),
        ] {
            instance
                .request(
                    "view.event",
                    json!({ "view": "git.configure", "event": { "target": target, "type": "change", "value": value } }),
                    vec![],
                    limit,
                )
                .unwrap();
        }
        instance
            .request(
                "view.event",
                json!({ "view": "git.configure", "event": { "target": "save", "type": "click" } }),
                vec![],
                limit,
            )
            .unwrap();
        let test_res = instance
            .request(
                "view.event",
                json!({ "view": "git.configure", "event": { "target": "test", "type": "click" } }),
                vec![],
                limit,
            )
            .unwrap();
        eprintln!(
            "[LIVE HTTPS] test_connection => {}",
            test_res["data"]["status"]
        );
        assert_eq!(test_res["data"]["status_error"], json!(false), "{test_res}");

        instance.services().add_doc(
            "From-Web-HTTPS-Relay",
            "# Pushed via Zero-Knowledge TLS 1.3 WebSocket Relay\n\nGitHub HTTPS + PAT verified end-to-end.\n",
        );
        let sync_res = instance
            .request(
                "command.run",
                json!({ "command": "git.sync", "workspace": WORKSPACE }),
                vec![],
                limit,
            )
            .unwrap();
        let msg = sync_res["data"]["message"].as_str().unwrap_or_default();
        eprintln!("[LIVE HTTPS] sync => {msg}");
        assert!(
            msg.contains("committed and pushed"),
            "HTTPS push failed: {msg}"
        );
        assert!(
            instance
                .services()
                .documents
                .values()
                .any(|(title, _)| title == "README"),
            "expected README.md pulled from GitHub over HTTPS relay"
        );
    }

    // --------------------------------------------------------- 2) LIVE SSH + P-384 Deploy Key via WS relay
    {
        let mut instance = Instance::new(
            runtime,
            plugin,
            grants,
            LiveRelayHost::new(relay_base, cookie_file),
        )
        .unwrap();
        instance
            .request(
                "plugin.activate",
                json!({ "settings": { "author_name": "RefMD Live Test", "author_email": "refmd@localhost" }, "language": "en" }),
                vec![],
                limit,
            )
            .unwrap();
        instance
            .request(
                "command.run",
                json!({ "command": "git.configure", "workspace": WORKSPACE }),
                vec![],
                limit,
            )
            .unwrap();
        let ssh_url = format!("git@github.com:{repo}.git");
        instance
            .request(
                "view.event",
                json!({ "view": "git.configure", "event": { "target": "url", "type": "change", "value": ssh_url } }),
                vec![],
                limit,
            )
            .unwrap();
        let kg = instance
            .request(
                "view.event",
                json!({ "view": "git.configure", "event": { "target": "keygen-p384", "type": "click" } }),
                vec![],
                limit,
            )
            .unwrap();
        let pubkey = kg["data"]["ssh_public_key"]
            .as_str()
            .expect("P-384 pubkey")
            .to_owned();
        eprintln!("[LIVE SSH] generated key => {}", &pubkey[..48]);
        assert!(pubkey.starts_with("ecdsa-sha2-nistp384 "));

        // Register P-384 public key as a write-enabled Deploy Key on GitHub!
        let pub_file = std::env::temp_dir().join("refmd_live_p384.pub");
        std::fs::write(&pub_file, format!("{pubkey}\n")).unwrap();
        let add_key = Command::new("gh")
            .args([
                "repo",
                "deploy-key",
                "add",
                pub_file.to_str().unwrap(),
                "--repo",
                &repo,
                "--title",
                "RefMD Live P-384 E2E Test",
                "--allow-write",
            ])
            .output()
            .expect("gh repo deploy-key add");
        assert!(
            add_key.status.success(),
            "gh deploy-key add failed: {}",
            String::from_utf8_lossy(&add_key.stderr)
        );
        let _ = std::fs::remove_file(&pub_file);

        instance
            .request(
                "view.event",
                json!({ "view": "git.configure", "event": { "target": "save", "type": "click" } }),
                vec![],
                limit,
            )
            .unwrap();
        // First connect stops for TOFU host key verification and MUST recognize GitHub!
        let tofu = instance
            .request(
                "view.event",
                json!({ "view": "git.configure", "event": { "target": "test", "type": "click" } }),
                vec![],
                limit,
            )
            .unwrap();
        eprintln!(
            "[LIVE SSH] TOFU host key => alg={} fp={} well_known={}",
            tofu["data"]["pending_host_alg"],
            tofu["data"]["pending_host_fp"],
            tofu["data"]["pending_well_known"]
        );
        assert_eq!(
            tofu["data"]["pending_well_known"].as_str(),
            Some("github.com"),
            "expected GitHub's published host key to be recognized, got: {tofu}"
        );

        instance
            .request(
                "view.event",
                json!({ "view": "git.configure", "event": { "target": "trust-host", "type": "click" } }),
                vec![],
                limit,
            )
            .unwrap();
        let test_ok = instance
            .request(
                "view.event",
                json!({ "view": "git.configure", "event": { "target": "test", "type": "click" } }),
                vec![],
                limit,
            )
            .unwrap();
        eprintln!(
            "[LIVE SSH] test_connection => {} (kex={:?})",
            test_ok["data"]["status"],
            instance.services().last_kex
        );
        assert_eq!(test_ok["data"]["status_error"], json!(false), "{test_ok}");

        instance.services().add_doc(
            "From-Web-SSH-P384-Relay",
            "# Pushed via Zero-Knowledge SSHv2 WebSocket Relay\n\nGitHub SSH + NIST P-384 Deploy Key verified end-to-end.\n",
        );
        let sync_res = instance
            .request(
                "command.run",
                json!({ "command": "git.sync", "workspace": WORKSPACE }),
                vec![],
                limit,
            )
            .unwrap();
        let msg = sync_res["data"]["message"].as_str().unwrap_or_default();
        eprintln!("[LIVE SSH] sync => {msg}");
        assert!(
            msg.contains("committed and pushed"),
            "SSH push failed: {msg}"
        );
        assert!(
            instance
                .services()
                .documents
                .values()
                .any(|(title, _)| title == "From-Web-HTTPS-Relay"),
            "expected HTTPS-pushed note to be pulled over SSH relay"
        );
    }
}
