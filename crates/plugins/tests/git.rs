//! Runs the official Git plugin, when it has been built, in the native runtime
//! against a local smart HTTP server: `git http-backend` behind a small HTTP
//! server, with an in-memory workspace.
//!
//! Build the plugin first: `cargo build --release --target
//! wasm32-unknown-unknown` in `plugins/`. The test is skipped when the module
//! or `git` is missing.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use refmd_plugins::PluginError;
use refmd_plugins::capability::{Capability, Grants};
use refmd_plugins::dispatch::Services;
use refmd_plugins::native::{Instance, Runtime};
use serde_json::{Value, json};

const ORIGIN: &str = "https://git.test";
const WORKSPACE: &str = "workspace-1";
/// `user:secret`, which the test server requires.
const AUTHORIZATION: &str = "Basic dXNlcjpzZWNyZXQ=";

// ---------------------------------------------------------------- base64

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn encode64(bytes: &[u8]) -> String {
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let value = chunk.iter().enumerate().fold(0u32, |acc, (index, byte)| {
            acc | (u32::from(*byte) << (16 - 8 * index))
        });
        for index in 0..4 {
            if index <= chunk.len() {
                out.push(ALPHABET[(value >> (18 - 6 * index) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn decode64(text: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buffer = 0u32;
    let mut bits = 0;
    for byte in text.bytes().filter(|byte| *byte != b'=') {
        let value = ALPHABET
            .iter()
            .position(|letter| *letter == byte)
            .expect("base64") as u32;
        buffer = (buffer << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
        }
    }
    out
}

// ------------------------------------------------------ smart HTTP server

/// Serves the repositories under `root` with `git http-backend`. Without
/// `version_two`, the `Git-Protocol` header is not passed on, so the server
/// speaks the original protocol.
fn start_server(root: PathBuf, version_two: bool) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let root = root.clone();
            std::thread::spawn(move || {
                let _ = serve(stream, &root, version_two);
            });
        }
    });
    port
}

fn serve(mut stream: TcpStream, root: &Path, version_two: bool) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let target = parts.next().unwrap_or_default().to_owned();
    let mut headers = BTreeMap::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_owned());
        }
    }
    let length: usize = headers
        .get("content-length")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;

    if headers.get("authorization").map(String::as_str) != Some(AUTHORIZATION) {
        stream.write_all(b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"git\"\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
        return Ok(());
    }
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let mut command = Command::new("git");
    command
        .arg("http-backend")
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("GIT_PROJECT_ROOT", root)
        .env("GIT_HTTP_EXPORT_ALL", "1")
        .env("REQUEST_METHOD", &method)
        .env("PATH_INFO", path)
        .env("QUERY_STRING", query)
        .env(
            "CONTENT_TYPE",
            headers.get("content-type").cloned().unwrap_or_default(),
        )
        .env("CONTENT_LENGTH", length.to_string())
        .env("REMOTE_USER", "user")
        .env("REMOTE_ADDR", "127.0.0.1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if version_two && let Some(protocol) = headers.get("git-protocol") {
        command.env("HTTP_GIT_PROTOCOL", protocol);
    }
    let mut child = command.spawn()?;
    child.stdin.take().unwrap().write_all(&body)?;
    let output = child.wait_with_output()?;
    let split = output
        .stdout
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|index| (index, 4))
        .or_else(|| {
            output
                .stdout
                .windows(2)
                .position(|window| window == b"\n\n")
                .map(|index| (index, 2))
        });
    let (head, content) = match split {
        Some((index, separator)) => (&output.stdout[..index], &output.stdout[index + separator..]),
        None => (&output.stdout[..], &[][..]),
    };
    let mut status = "200 OK".to_owned();
    let mut response_headers = String::new();
    for line in String::from_utf8_lossy(head).lines() {
        if let Some(value) = line.strip_prefix("Status:") {
            status = value.trim().to_owned();
        } else if !line.is_empty() {
            response_headers.push_str(line);
            response_headers.push_str("\r\n");
        }
    }
    write!(
        stream,
        "HTTP/1.1 {status}\r\n{response_headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
        content.len()
    )?;
    stream.write_all(content)?;
    Ok(())
}

/// Performs an HTTP/1.1 request against the local server.
fn http(
    port: u16,
    method: &str,
    path: &str,
    headers: &[(String, String)],
    body: &[u8],
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .unwrap();
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: git.test\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).unwrap();
    stream.write_all(body).unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).unwrap();
    let end = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .unwrap();
    let head = String::from_utf8_lossy(&response[..end]).into_owned();
    let mut lines = head.lines();
    let status: u16 = lines
        .next()
        .unwrap()
        .split_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_owned(), value.trim().to_owned()))
        .collect();
    (status, headers, response[end + 4..].to_vec())
}

// ------------------------------------------------------------- workspace

#[derive(Clone)]
struct Document {
    location: String,
    text: String,
}

/// An in-memory client: documents, plugin data, credentials, notifications,
/// and HTTP to the local server.
#[derive(Default)]
struct Client {
    port: u16,
    documents: BTreeMap<String, Document>,
    data: BTreeMap<String, Value>,
    credentials: BTreeMap<String, String>,
    notifications: Vec<(String, String)>,
    next: u32,
    /// Whether a protocol version 2 fetch command was sent.
    version_two_fetch: bool,
    /// Folders by identifier, as their paths.
    folders: BTreeMap<String, String>,
}

impl Client {
    fn add(&mut self, location: &str, text: &str) -> String {
        self.next += 1;
        let id = format!("doc-{}", self.next);
        self.documents.insert(
            id.clone(),
            Document {
                location: location.into(),
                text: text.into(),
            },
        );
        id
    }

    fn find(&self, title: &str) -> Option<(&String, &Document)> {
        self.documents
            .iter()
            .find(|(_, document)| document.location.rsplit('/').next() == Some(title))
    }

    fn text(&self, title: &str) -> String {
        self.find(title)
            .map(|(_, document)| document.text.clone())
            .unwrap_or_else(|| panic!("no document {title}"))
    }

    fn set_text(&mut self, title: &str, text: &str) {
        let id = self.find(title).unwrap().0.clone();
        self.documents.get_mut(&id).unwrap().text = text.into();
    }
}

impl Client {
    fn documents_list(&mut self, _workspace: Option<&str>) -> Result<Value, PluginError> {
        Ok(Value::Array(
            self.documents
                .iter()
                .map(|(id, document)| {
                    json!({
                        "workspace": WORKSPACE,
                        "document": id,
                        "path": document.location,
                        "title": document.location.rsplit('/').next().unwrap(),
                        "type": null,
                    })
                })
                .collect(),
        ))
    }

    fn document_get(&mut self, document: &str) -> Result<Value, PluginError> {
        let found = self
            .documents
            .get(document)
            .ok_or_else(|| PluginError::new("not_found", document))?;
        Ok(
            json!({ "workspace": WORKSPACE, "document": document, "title": found.location.rsplit('/').next().unwrap(), "type": null, "text": found.text }),
        )
    }

    fn document_create(&mut self, request: &Value) -> Result<Value, PluginError> {
        let title = request["title"].as_str().unwrap();
        let location = match request["parent"].as_str() {
            Some(parent) => format!("{}/{title}", self.folders[parent]),
            None => title.to_owned(),
        };
        let id = self.add(&location, request["text"].as_str().unwrap_or_default());
        Ok(json!({ "document": id }))
    }

    fn folders_list(&mut self, _workspace: Option<&str>) -> Result<Value, PluginError> {
        Ok(Value::Array(
            self.folders
                .iter()
                .map(|(id, path)| json!({ "workspace": WORKSPACE, "folder": id, "path": path, "title": path.rsplit('/').next().unwrap() }))
                .collect(),
        ))
    }

    fn folder_create(&mut self, request: &Value) -> Result<Value, PluginError> {
        let title = request["title"].as_str().unwrap();
        let path = match request["parent"].as_str() {
            Some(parent) => format!("{}/{title}", self.folders[parent]),
            None => title.to_owned(),
        };
        let id = format!("folder-{}", self.folders.len() + 1);
        self.folders.insert(id.clone(), path);
        Ok(json!({ "folder": id }))
    }

    fn document_edit(&mut self, document: &str, edit: &Value) -> Result<Value, PluginError> {
        let found = self
            .documents
            .get_mut(document)
            .ok_or_else(|| PluginError::new("not_found", document))?;
        if let Some(text) = edit["text"].as_str() {
            found.text = text.into();
        } else {
            let start = edit["start"].as_u64().unwrap() as usize;
            let end = edit["end"].as_u64().unwrap() as usize;
            found
                .text
                .replace_range(start..end, edit["insert"].as_str().unwrap());
        }
        Ok(Value::Null)
    }

    fn data_get(&mut self, _plugin: &str, place: &Value) -> Result<Value, PluginError> {
        Ok(self
            .data
            .get(&place.to_string())
            .cloned()
            .unwrap_or(Value::Null))
    }

    fn data_set(
        &mut self,
        _plugin: &str,
        place: &Value,
        value: &Value,
    ) -> Result<Value, PluginError> {
        self.data.insert(place.to_string(), value.clone());
        Ok(Value::Null)
    }

    fn http_fetch(&mut self, request: &Value) -> Result<Value, PluginError> {
        let url = request["url"].as_str().unwrap();
        let path = url
            .strip_prefix(ORIGIN)
            .ok_or_else(|| PluginError::denied("another origin"))?;
        let headers: Vec<(String, String)> = request["headers"]
            .as_object()
            .map(|map| {
                map.iter()
                    .map(|(name, value)| {
                        (name.clone(), value.as_str().unwrap_or_default().to_owned())
                    })
                    .collect()
            })
            .unwrap_or_default();
        let body = request["body"].as_str().map(decode64).unwrap_or_default();
        if body.windows(13).any(|window| window == b"command=fetch") {
            self.version_two_fetch = true;
        }
        let (status, headers, body) = http(
            self.port,
            request["method"].as_str().unwrap(),
            path,
            &headers,
            &body,
        );
        let headers: serde_json::Map<String, Value> = headers
            .into_iter()
            .map(|(name, value)| (name, Value::String(value)))
            .collect();
        Ok(json!({ "status": status, "headers": headers, "body": encode64(&body) }))
    }

    fn credential_get(&mut self, _plugin: &str, name: &str) -> Result<Value, PluginError> {
        Ok(self
            .credentials
            .get(name)
            .map(|value| Value::String(value.clone()))
            .unwrap_or(Value::Null))
    }

    fn credential_set(
        &mut self,
        _plugin: &str,
        name: &str,
        value: Option<&str>,
    ) -> Result<Value, PluginError> {
        match value {
            Some(value) => self.credentials.insert(name.into(), value.into()),
            None => self.credentials.remove(name),
        };
        Ok(Value::Null)
    }

    fn record_notification(&mut self, message: &Value) -> Result<Value, PluginError> {
        self.notifications.push((
            message["title"].as_str().unwrap_or_default().into(),
            message["body"].as_str().unwrap_or_default().into(),
        ));
        Ok(Value::Null)
    }
}

impl Services for Client {
    fn engine(&mut self, method: &str, params: &Value) -> Result<Value, PluginError> {
        let text = |name: &str| params[name].as_str().unwrap_or_default().to_owned();
        match method {
            "documents.list" => self.documents_list(params["workspace"].as_str()),
            "document.get" => self.document_get(&text("document")),
            "document.create" => self.document_create(params),
            "folders.list" => self.folders_list(params["workspace"].as_str()),
            "folder.create" => self.folder_create(params),
            "document.edit" => self.document_edit(&text("document"), params),
            "data.get" => self.data_get("", &params["place"]),
            "data.set" => self.data_set("", &params["place"], &params["value"]),
            "credentials.get" => self.credential_get("", &text("name")),
            "credentials.set" => self.credential_set("", &text("name"), params["value"].as_str()),
            other => Err(PluginError::new("not_found", other)),
        }
    }

    fn fetch(&mut self, request: &Value) -> Result<Value, PluginError> {
        self.http_fetch(request)
    }

    fn ssh_exec(&mut self, request: &Value) -> Result<Value, PluginError> {
        use refmd_git_transport::ssh::{GitSshService, SshGitExecRequest, ssh_git_exec};
        use refmd_git_transport::ssh_keys::SshKeyPair;
        use refmd_git_transport::{TokioTcpByteStream, TransportError};

        let host = request["host"].as_str().unwrap_or("127.0.0.1").to_owned();
        let port = request["port"].as_u64().unwrap_or(22) as u16;
        let username = request["username"].as_str().unwrap_or("git").to_owned();
        let private_key = request["private_key"].as_str().unwrap_or_default();
        let key = SshKeyPair::parse_openssh_private_key(private_key)
            .map_err(|e| PluginError::invalid(e.to_string()))?;
        let expected_fp = request["expected_host_fingerprint"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned);
        let service = GitSshService::from_name(request["service"].as_str().unwrap_or_default())
            .ok_or_else(|| PluginError::invalid("invalid service"))?;
        let repo_path = request["repo_path"].as_str().unwrap_or_default().to_owned();
        let protocol_v2 = request["protocol_v2"].as_bool().unwrap_or(true);
        let stdin = request["stdin"].as_str().map(decode64).unwrap_or_default();

        // Map test hostname `ssh.test` to loopback 127.0.0.1.
        let connect_host = if host == "ssh.test" {
            "127.0.0.1".to_owned()
        } else {
            host
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        match rt.block_on(async move {
            let mut stream = TokioTcpByteStream::connect(&connect_host, port).await?;
            ssh_git_exec(
                &mut stream,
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
            Ok(resp) => Ok(json!({
                "stdout": encode64(&resp.stdout),
                "stderr": resp.stderr,
                "exit_status": resp.exit_status,
                "host_key_algorithm": resp.host_key_algorithm,
                "host_key_fingerprint": resp.host_key_fingerprint,
                "kex_algorithm": resp.kex_algorithm,
            })),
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
        use refmd_git_transport::ssh_keys::{SshKeyKind, SshKeyPair};

        let kind = request["algorithm"]
            .as_str()
            .and_then(SshKeyKind::from_name)
            .unwrap_or(SshKeyKind::EcdsaP384);
        let comment = request["comment"].as_str().unwrap_or("refmd");
        let pair =
            SshKeyPair::generate(kind, comment).map_err(|e| PluginError::failed(e.to_string()))?;
        let generated = pair
            .to_generated()
            .map_err(|e| PluginError::failed(e.to_string()))?;
        Ok(json!({
            "algorithm": generated.algorithm,
            "private_key": generated.private_key_openssh,
            "public_key": generated.public_key_openssh,
            "fingerprint": generated.fingerprint,
        }))
    }

    fn notify(&mut self, _plugin: &str, message: &Value) -> Result<Value, PluginError> {
        self.record_notification(message)
    }
}

// ----------------------------------------------------------------- Git

fn git(directory: &Path, arguments: &[&str]) -> String {
    let output = Command::new("git")
        .args(arguments)
        .current_dir(directory)
        .env("GIT_AUTHOR_NAME", "Remote")
        .env("GIT_AUTHOR_EMAIL", "remote@example.com")
        .env("GIT_COMMITTER_NAME", "Remote")
        .env("GIT_COMMITTER_EMAIL", "remote@example.com")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {arguments:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// A bare repository with a first commit, and a working clone of it.
fn repository(root: &Path) -> PathBuf {
    let seed = root.join("seed");
    std::fs::create_dir_all(&seed).unwrap();
    git(&seed, &["init", "-q", "-b", "main"]);
    std::fs::write(seed.join("LICENSE"), "MIT\n").unwrap();
    std::fs::write(
        seed.join("Existing.md"),
        "# Existing\n\nFrom the repository.\n",
    )
    .unwrap();
    git(&seed, &["add", "."]);
    git(&seed, &["commit", "-q", "-m", "First"]);
    git(root, &["clone", "-q", "--bare", "seed", "repo.git"]);
    let work = root.join("work");
    git(root, &["clone", "-q", "repo.git", "work"]);
    work
}

fn module() -> Option<Vec<u8>> {
    let path = format!(
        "{}/../../plugins/target/wasm32-unknown-unknown/release/refmd_plugin_git.wasm",
        env!("CARGO_MANIFEST_DIR")
    );
    std::fs::read(path).ok()
}

fn available() -> Option<Vec<u8>> {
    let module = module();
    if module.is_none() {
        eprintln!("skipped: the official plugins are not built");
    }
    let git = Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|output| output.status.success());
    if !git {
        eprintln!("skipped: git is not installed");
        return None;
    }
    module
}

fn grants() -> Grants {
    Grants(
        [
            Capability::ReadDocuments,
            Capability::WriteDocuments,
            Capability::Credentials,
            Capability::Notifications,
            Capability::Network(ORIGIN.into()),
        ]
        .into(),
    )
}

const LIMIT: Duration = Duration::from_secs(60);

fn request(instance: &mut Instance<Client>, method: &str, params: Value) -> Value {
    instance
        .request(method, params, vec![], LIMIT)
        .unwrap_or_else(|error| panic!("{method}: {error}"))
}

/// Runs the plugin's synchronization command and returns the message it
/// shows.
fn synchronize(instance: &mut Instance<Client>) -> String {
    let view = request(
        instance,
        "command.run",
        json!({ "command": "git.sync", "workspace": WORKSPACE }),
    );
    view["data"]["message"].as_str().unwrap().to_owned()
}

fn configure(instance: &mut Instance<Client>) {
    request(
        instance,
        "command.run",
        json!({ "command": "git.configure", "workspace": WORKSPACE }),
    );
    for (control, value) in [
        ("url", "https://git.test/repo.git"),
        ("branch", "main"),
        ("username", "user"),
        ("secret", "secret"),
    ] {
        request(
            instance,
            "view.event",
            json!({ "view": "git.configure", "event": { "target": control, "type": "change", "value": value } }),
        );
    }
    let view = request(
        instance,
        "view.event",
        json!({ "view": "git.configure", "event": { "target": "save", "type": "click" } }),
    );
    assert!(view.to_string().contains("Saved."), "{view}");
}

fn start(module: &[u8], version_two: bool) -> (tempdir::Directory, PathBuf, Instance<Client>) {
    let directory = tempdir::Directory::new();
    let work = repository(directory.path());
    let port = start_server(directory.path().to_owned(), version_two);
    let runtime = Box::leak(Box::new(Runtime::new().unwrap()));
    let plugin = Box::leak(Box::new(runtime.load(module).unwrap()));
    assert_eq!(plugin.manifest.id, "org.refmd.git");
    let client = Client {
        port,
        ..Client::default()
    };
    let mut instance = Instance::new(runtime, plugin, grants(), client).unwrap();
    request(
        &mut instance,
        "plugin.activate",
        json!({ "capabilities": [], "settings": { "author_name": "Ada", "author_email": "ada@example.com" }, "language": "en" }),
    );
    (directory, work, instance)
}

#[test]
fn the_git_plugin_synchronizes_a_workspace_with_a_repository() {
    let Some(module) = available() else { return };
    let (_directory, work, mut instance) = start(&module, true);
    instance
        .services()
        .add("Welcome", "# Welcome\n\nline one\nline two\nline three\n");
    instance
        .services()
        .add("Projects/Plan: Q3", "# Plan\n\nfirst\nsecond\nthird\n");
    configure(&mut instance);

    // The first synchronization exports the documents and imports the
    // repository's Markdown file.
    let message = synchronize(&mut instance);
    assert!(message.contains("files committed and pushed"), "{message}");
    git(&work, &["pull", "-q"]);
    assert_eq!(
        std::fs::read_to_string(work.join("Welcome.md")).unwrap(),
        "# Welcome\n\nline one\nline two\nline three\n"
    );
    assert!(work.join("Projects/Plan%3A Q3.md").exists());
    assert_eq!(
        std::fs::read_to_string(work.join("LICENSE")).unwrap(),
        "MIT\n"
    );
    assert_eq!(
        instance.services().text("Existing"),
        "# Existing\n\nFrom the repository.\n"
    );
    let log = git(&work, &["log", "-1", "--format=%an <%ae> %s"]);
    assert_eq!(log.trim(), "Ada <ada@example.com> Synchronize from RefMD");
    assert_eq!(synchronize(&mut instance), "Already up to date.");

    // A commit in the repository is applied to the documents, fetched with
    // protocol version 2.
    std::fs::write(
        work.join("Welcome.md"),
        "# Welcome\n\nline one\nline two\nline three\nline four from Git\n",
    )
    .unwrap();
    std::fs::write(work.join("New note.md"), "Created in Git.\n").unwrap();
    std::fs::create_dir_all(work.join("Ideas/Later")).unwrap();
    std::fs::write(work.join("Ideas/Later/Q%3F.md"), "In a folder.\n").unwrap();
    git(&work, &["add", "."]);
    git(&work, &["commit", "-q", "-m", "Remote edit"]);
    git(&work, &["push", "-q"]);
    let message = synchronize(&mut instance);
    assert!(
        message.contains("3 documents updated from Git"),
        "{message}"
    );
    assert!(
        instance
            .services()
            .text("Welcome")
            .ends_with("line four from Git\n")
    );
    assert_eq!(instance.services().text("New note"), "Created in Git.\n");
    assert!(instance.services().version_two_fetch);
    // A file in folders becomes a document in folders of the same titles.
    let (_, idea) = instance.services().find("Q?").unwrap();
    assert_eq!(idea.location, "Ideas/Later/Q?");
    assert_eq!(
        instance
            .services()
            .folders
            .values()
            .cloned()
            .collect::<Vec<_>>(),
        ["Ideas", "Ideas/Later"]
    );
    assert_eq!(synchronize(&mut instance), "Already up to date.");

    // Concurrent changes to different lines are merged, and the merge is
    // pushed.
    instance.services().set_text(
        "Plan: Q3",
        "# Plan\n\nfirst, edited in RefMD\nsecond\nthird\n",
    );
    std::fs::write(
        work.join("Projects/Plan%3A Q3.md"),
        "# Plan\n\nfirst\nsecond\nthird, edited in Git\n",
    )
    .unwrap();
    git(&work, &["commit", "-q", "-am", "Concurrent edit"]);
    git(&work, &["push", "-q"]);
    synchronize(&mut instance);
    let merged = "# Plan\n\nfirst, edited in RefMD\nsecond\nthird, edited in Git\n";
    assert_eq!(instance.services().text("Plan: Q3"), merged);
    git(&work, &["pull", "-q"]);
    assert_eq!(
        std::fs::read_to_string(work.join("Projects/Plan%3A Q3.md")).unwrap(),
        merged
    );

    // Overlapping changes keep both versions and notify the user.
    instance.services().set_text(
        "Welcome",
        "# Welcome\n\nline one\nline two in RefMD\nline three\nline four from Git\n",
    );
    std::fs::write(
        work.join("Welcome.md"),
        "# Welcome\n\nline one\nline two in Git\nline three\nline four from Git\n",
    )
    .unwrap();
    git(&work, &["commit", "-q", "-am", "Conflicting edit"]);
    git(&work, &["push", "-q"]);
    let message = synchronize(&mut instance);
    assert!(message.contains("1 conflicts"), "{message}");
    let text = instance.services().text("Welcome");
    assert!(
        text.contains("<<<<<<< RefMD\nline two in RefMD\n=======\nline two in Git\n>>>>>>> Git\n"),
        "{text}"
    );
    assert!(
        instance
            .services()
            .notifications
            .iter()
            .any(|(title, body)| title == "Git conflicts" && body.contains("Welcome"))
    );
    // Conflict safety guard: unresolved conflict markers MUST NOT be pushed to remote!
    git(&work, &["pull", "-q"]);
    assert_eq!(
        std::fs::read_to_string(work.join("Welcome.md")).unwrap(),
        "# Welcome\n\nline one\nline two in Git\nline three\nline four from Git\n"
    );

    // Resolve the conflict via the Git panel's one-click "Keep RefMD" button,
    // set a custom commit message, and sync -> resolved text is cleanly pushed!
    let panel = request(
        &mut instance,
        "view.open",
        json!({ "view": "git.panel", "workspace": WORKSPACE }),
    );
    assert_eq!(panel["data"]["conflict_count"], json!(1), "{panel}");
    let resolved_view = request(
        &mut instance,
        "view.event",
        json!({ "view": "git.panel", "event": { "target": "resolve-ours-0", "type": "click" } }),
    );
    assert_eq!(
        resolved_view["data"]["conflict_count"],
        json!(0),
        "{resolved_view}"
    );
    assert_eq!(
        instance.services().text("Welcome"),
        "# Welcome\n\nline one\nline two in RefMD\nline three\nline four from Git\n"
    );
    request(
        &mut instance,
        "view.event",
        json!({ "view": "git.panel", "event": { "target": "commit_message", "type": "change", "value": "Resolve Welcome conflict" } }),
    );
    let pushed_view = request(
        &mut instance,
        "view.event",
        json!({ "view": "git.panel", "event": { "target": "push", "type": "click" } }),
    );
    assert_eq!(
        pushed_view["data"]["status_error"],
        json!(false),
        "{pushed_view}"
    );
    git(&work, &["pull", "-q"]);
    assert_eq!(
        std::fs::read_to_string(work.join("Welcome.md")).unwrap(),
        "# Welcome\n\nline one\nline two in RefMD\nline three\nline four from Git\n"
    );
    let last_subject = git(&work, &["log", "-1", "--pretty=%s"]);
    assert_eq!(last_subject.trim(), "Resolve Welcome conflict");

    // A file deleted in Git stops the document's synchronization.
    git(&work, &["rm", "-q", "New note.md"]);
    git(&work, &["commit", "-q", "-m", "Delete"]);
    git(&work, &["push", "-q"]);
    let message = synchronize(&mut instance);
    assert!(message.contains("no longer in Git"), "{message}");
    assert_eq!(synchronize(&mut instance), "Already up to date.");
    git(&work, &["pull", "-q"]);
    assert!(!work.join("New note.md").exists());

    // The background task synchronizes too.
    instance
        .services()
        .set_text("Existing", "# Existing\n\nEdited by the task.\n");
    request(&mut instance, "task.run", json!({ "task": "sync" }));
    git(&work, &["pull", "-q"]);
    assert_eq!(
        std::fs::read_to_string(work.join("Existing.md")).unwrap(),
        "# Existing\n\nEdited by the task.\n"
    );
}

#[test]
fn the_git_plugin_speaks_the_original_protocol_and_reports_bad_credentials() {
    let Some(module) = available() else { return };
    let (_directory, work, mut instance) = start(&module, false);
    instance.services().add("Notes", "Written in RefMD.\n");
    configure(&mut instance);
    let message = synchronize(&mut instance);
    assert!(message.contains("files committed and pushed"), "{message}");
    git(&work, &["pull", "-q"]);
    assert_eq!(
        std::fs::read_to_string(work.join("Notes.md")).unwrap(),
        "Written in RefMD.\n"
    );

    std::fs::write(work.join("Notes.md"), "Written in RefMD.\nAnd in Git.\n").unwrap();
    git(&work, &["commit", "-q", "-am", "Remote"]);
    git(&work, &["push", "-q"]);
    synchronize(&mut instance);
    assert_eq!(
        instance.services().text("Notes"),
        "Written in RefMD.\nAnd in Git.\n"
    );
    assert!(
        !instance.services().version_two_fetch,
        "the server spoke the original protocol"
    );

    instance
        .services()
        .credentials
        .insert(format!("workspace:{WORKSPACE}"), "wrong".into());
    assert_eq!(
        synchronize(&mut instance),
        "the Git server requires valid credentials"
    );
}

#[test]
fn the_git_plugin_creates_the_branch_of_an_empty_repository() {
    let Some(module) = available() else { return };
    let (directory, _work, mut instance) = start(&module, true);
    git(
        directory.path(),
        &["init", "-q", "--bare", "-b", "main", "empty.git"],
    );
    request(
        &mut instance,
        "command.run",
        json!({ "command": "git.configure", "workspace": WORKSPACE }),
    );
    for (control, value) in [
        ("url", "https://git.test/empty.git"),
        ("branch", "notes"),
        ("folder", "docs/refmd"),
        ("username", "user"),
        ("secret", "secret"),
    ] {
        request(
            &mut instance,
            "view.event",
            json!({ "view": "git.configure", "event": { "target": control, "type": "change", "value": value } }),
        );
    }
    request(
        &mut instance,
        "view.event",
        json!({ "view": "git.configure", "event": { "target": "save", "type": "click" } }),
    );
    instance.services().add("Inbox/Today", "- [ ] write\n");
    let message = synchronize(&mut instance);
    assert!(
        message.contains("1 files committed and pushed"),
        "{message}"
    );
    let clone = directory.path().join("empty-clone");
    git(
        directory.path(),
        &["clone", "-q", "-b", "notes", "empty.git", "empty-clone"],
    );
    assert_eq!(
        std::fs::read_to_string(clone.join("docs/refmd/Inbox/Today.md")).unwrap(),
        "- [ ] write\n"
    );
}

#[test]
fn the_git_plugin_declines_sha256_repositories() {
    let Some(module) = available() else { return };
    for version_two in [true, false] {
        let (directory, _work, mut instance) = start(&module, version_two);
        git(
            directory.path(),
            &[
                "init",
                "-q",
                "--bare",
                "--object-format=sha256",
                "-b",
                "main",
                "sha256.git",
            ],
        );
        request(
            &mut instance,
            "command.run",
            json!({ "command": "git.configure", "workspace": WORKSPACE }),
        );
        for (control, value) in [
            ("url", "https://git.test/sha256.git"),
            ("username", "user"),
            ("secret", "secret"),
        ] {
            request(
                &mut instance,
                "view.event",
                json!({ "view": "git.configure", "event": { "target": control, "type": "change", "value": value } }),
            );
        }
        request(
            &mut instance,
            "view.event",
            json!({ "view": "git.configure", "event": { "target": "save", "type": "click" } }),
        );
        instance.services().add("Notes", "text\n");
        let message = synchronize(&mut instance);
        assert_eq!(
            message, "unsupported repository: the repository uses sha256 object identifiers",
            "{version_two}"
        );
    }
}

#[test]
fn the_git_plugin_synchronizes_over_pqc_ssh_with_p384_key_and_tofu_pinning() {
    let Some(module) = available() else { return };
    if !Path::new("/usr/bin/sshd").exists()
        || Command::new("ssh-keygen").arg("-?").output().is_err()
    {
        return;
    }

    let directory = tempdir::Directory::new();
    let work = repository(directory.path());
    let repo_path = directory.path().join("repo.git");

    // Generate P-384 SSH host key for local OpenSSH daemon.
    let host_key_path = directory.path().join("ssh_host_ecdsa_key");
    assert!(
        Command::new("ssh-keygen")
            .args([
                "-t",
                "ecdsa",
                "-b",
                "384",
                "-N",
                "",
                "-f",
                host_key_path.to_str().unwrap()
            ])
            .status()
            .unwrap()
            .success()
    );

    let probe = TcpListener::bind("127.0.0.1:0").unwrap();
    let ssh_port = probe.local_addr().unwrap().port();
    drop(probe);

    let grants = Grants(
        [
            Capability::ReadDocuments,
            Capability::WriteDocuments,
            Capability::Credentials,
            Capability::Notifications,
            Capability::ssh_for("ssh.test", ssh_port).unwrap(),
        ]
        .into(),
    );
    let runtime = Box::leak(Box::new(Runtime::new().unwrap()));
    let plugin = Box::leak(Box::new(runtime.load(&module).unwrap()));
    let mut instance = Instance::new(runtime, plugin, grants, Client::default()).unwrap();
    request(
        &mut instance,
        "plugin.activate",
        json!({ "settings": { "author_name": "Ada", "author_email": "ada@example.com" } }),
    );

    // 1. Open Git config view and generate a P-384 SSH key via `ssh.keygen`!
    request(
        &mut instance,
        "command.run",
        json!({ "command": "git.configure", "workspace": WORKSPACE }),
    );
    let user = std::env::var("USER").unwrap_or_else(|_| "root".into());
    let ssh_url = format!(
        "ssh://{user}@ssh.test:{ssh_port}/{}",
        repo_path.to_str().unwrap().trim_start_matches('/')
    );
    request(
        &mut instance,
        "view.event",
        json!({ "view": "git.configure", "event": { "target": "url", "type": "change", "value": ssh_url } }),
    );
    let after_keygen = request(
        &mut instance,
        "view.event",
        json!({ "view": "git.configure", "event": { "target": "keygen-p384", "type": "click" } }),
    );
    let pubkey = after_keygen["data"]["ssh_public_key"]
        .as_str()
        .expect("expected generated P-384 public key")
        .to_owned();
    assert!(pubkey.starts_with("ecdsa-sha2-nistp384 "));

    // Register the generated P-384 public key in sshd's authorized_keys and launch sshd.
    let auth_keys = directory.path().join("authorized_keys");
    std::fs::write(&auth_keys, format!("{pubkey}\n")).unwrap();
    let sshd_config = directory.path().join("sshd_config");
    let pid_file = directory.path().join("sshd.pid");
    std::fs::write(
        &sshd_config,
        format!(
            "Port {ssh_port}\n\
             ListenAddress 127.0.0.1\n\
             HostKey {}\n\
             AuthorizedKeysFile {}\n\
             PidFile {}\n\
             PubkeyAuthentication yes\n\
             PasswordAuthentication no\n\
             KbdInteractiveAuthentication no\n\
             UsePAM no\n\
             StrictModes no\n\
             AcceptEnv GIT_PROTOCOL\n",
            host_key_path.display(),
            auth_keys.display(),
            pid_file.display()
        ),
    )
    .unwrap();
    let mut sshd = Command::new("/usr/bin/sshd")
        .args(["-D", "-e", "-f", sshd_config.to_str().unwrap()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn sshd");
    let mut listening = false;
    for _ in 0..40 {
        if TcpStream::connect(("127.0.0.1", ssh_port)).is_ok() {
            listening = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(listening, "sshd did not start");

    // 2. Save & Test connection -> MUST stop for TOFU host key verification first!
    request(
        &mut instance,
        "view.event",
        json!({ "view": "git.configure", "event": { "target": "save", "type": "click" } }),
    );
    let test_view = request(
        &mut instance,
        "view.event",
        json!({ "view": "git.configure", "event": { "target": "test", "type": "click" } }),
    );
    let pending_fp = test_view["data"]["pending_host_fp"]
        .as_str()
        .expect("expected TOFU pending_host_fp on first SSH connect");
    assert!(pending_fp.starts_with("SHA256:"));

    // 3. Click "Trust and pin host key" -> pins fingerprint in workspace config!
    let trusted_view = request(
        &mut instance,
        "view.event",
        json!({ "view": "git.configure", "event": { "target": "trust-host", "type": "click" } }),
    );
    assert_eq!(
        trusted_view["data"]["host_key_fingerprint"].as_str(),
        Some(pending_fp)
    );

    // 4. Add a local note and synchronize -> MUST pull Existing.md AND push PQCNote.md over SSH!
    instance
        .services()
        .add("PQCNote", "# Pushed over PQC SSH\n\nVerified with P-384.\n");
    let summary = synchronize(&mut instance);
    assert!(
        summary.contains("committed and pushed"),
        "expected SSH push summary, got: {summary}"
    );
    assert!(
        instance
            .services()
            .documents
            .values()
            .any(|d| d.location == "Existing" && d.text.contains("From the repository.")),
        "expected Existing.md pulled over SSH"
    );

    // Verify commit actually landed in the real bare git repo!
    git(&work, &["pull", "-q"]);
    assert_eq!(
        std::fs::read_to_string(work.join("PQCNote.md")).unwrap(),
        "# Pushed over PQC SSH\n\nVerified with P-384.\n"
    );

    // 5. Modify on the Git side and push to bare repo -> RefMD pulls the edit over SSH!
    std::fs::write(work.join("PQCNote.md"), "# Updated from Git over SSH\n").unwrap();
    git(&work, &["add", "PQCNote.md"]);
    git(&work, &["commit", "-q", "-m", "remote edit"]);
    git(&work, &["push", "-q"]);

    let summary2 = synchronize(&mut instance);
    assert!(
        summary2.contains("updated from Git"),
        "expected SSH pull summary, got: {summary2}"
    );
    assert!(
        instance
            .services()
            .documents
            .values()
            .any(|d| d.location == "PQCNote" && d.text == "# Updated from Git over SSH\n")
    );

    let _ = sshd.kill();
    let _ = sshd.wait();
}

mod tempdir {
    use std::path::{Path, PathBuf};

    /// A directory removed when dropped.
    pub struct Directory(PathBuf);

    impl Directory {
        pub fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "refmd-git-test-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        pub fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Directory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}
