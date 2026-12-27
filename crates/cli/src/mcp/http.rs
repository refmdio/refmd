//! MCP Streamable HTTP transport (`refmd mcp --http` / `refmd share mcp --http`).
//!
//! Serves the Model Context Protocol over HTTP/1.1 at `/mcp` alongside
//! self-hosted OAuth 2.1 + PKCE + Dynamic Client Registration endpoints
//! (`/.well-known/oauth-protected-resource`, `/.well-known/oauth-authorization-server`,
//! `/oauth/register`, `/oauth/authorize`, `/oauth/token`) so both local CLI
//! clients (Bearer token) and remote AI Custom Connectors (Meta Muse, Claude,
//! ChatGPT) can connect while keeping all RefMD decryption local.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use clap::Args;
use refmd_engine::session::guest::GuestLinkSession;
use serde_json::{Value, json};
use url::Url;

use super::oauth::{OAuthResponse, OAuthServer, random_token};
use super::{INVALID_REQUEST, MODERN, PARSE_ERROR, Server, SessionState};
use crate::error::CliError;

const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
const MAX_CONCURRENT_CONNS: usize = 64;
const MAX_SESSIONS: usize = 64;
const SESSION_IDLE_TTL: Duration = Duration::from_secs(2 * 3600);
const IO_TIMEOUT: Duration = Duration::from_secs(30);

/// CLI arguments enabling MCP Streamable HTTP transport (`--http`).
#[derive(Args, Clone, Debug, Default)]
pub struct HttpTransportArgs {
    /// Serve MCP Streamable HTTP on this address instead of stdio (defaults to
    /// `127.0.0.1:8787` when passed without an address).
    #[arg(
        long,
        value_name = "ADDR",
        num_args = 0..=1,
        default_missing_value = "127.0.0.1:8787"
    )]
    pub http: Option<String>,
    /// Static Bearer token / OAuth approval secret for `--http` (auto-generated
    /// at startup if omitted).
    #[arg(long, env = "REFMD_MCP_TOKEN", requires = "http")]
    pub token: Option<String>,
    /// Disable Bearer and OAuth authentication on loopback `--http` bindings
    /// (refused on non-loopback addresses or when `--public-url` is set).
    #[arg(long, requires = "http", conflicts_with = "token")]
    pub no_auth: bool,
    /// Public HTTPS origin URL (e.g. `https://mcp.example.com`) advertised in
    /// OAuth 2.1 metadata when exposed behind a reverse proxy or tunnel for
    /// remote Custom Connectors (Meta Muse, Claude, ChatGPT).
    #[arg(long, env = "REFMD_MCP_PUBLIC_URL", requires = "http")]
    pub public_url: Option<String>,
    /// Additional allowed browser `Origin` headers for `--http`; may be repeated.
    #[arg(long = "allow-origin", value_name = "ORIGIN", requires = "http")]
    pub allow_origins: Vec<String>,
}

impl HttpTransportArgs {
    pub fn into_config(self, scope_summary: String) -> Option<HttpConfig> {
        let bind = self.http?;
        Some(HttpConfig {
            bind,
            token: self.token,
            no_auth: self.no_auth,
            public_url: self.public_url,
            allow_origins: self.allow_origins,
            scope_summary,
        })
    }
}

/// Configuration for `refmd mcp --http` and `refmd share mcp --http`.
#[derive(Clone, Debug)]
pub struct HttpConfig {
    pub bind: String,
    pub token: Option<String>,
    pub no_auth: bool,
    pub public_url: Option<String>,
    pub allow_origins: Vec<String>,
    pub scope_summary: String,
}

/// Abstracts the JSON-RPC engine behind the Streamable HTTP transport so both
/// account-scoped [`Server`] and guest-scoped [`GuestLinkSession`] share one
/// implementation.
pub(crate) trait RpcHandler {
    fn handle_rpc(
        &mut self,
        session: Option<&mut SessionState>,
        message: Value,
    ) -> (Option<Value>, &'static str);
}

impl RpcHandler for Server<'_> {
    fn handle_rpc(
        &mut self,
        session: Option<&mut SessionState>,
        message: Value,
    ) -> (Option<Value>, &'static str) {
        if let Some(state) = session {
            self.swap_session(state);
            let reply = self.handle_value(message);
            let version = self.negotiated_version();
            self.swap_session(state);
            (reply, version)
        } else {
            let mut ephemeral = SessionState::default();
            self.swap_session(&mut ephemeral);
            let reply = self.handle_value(message);
            let version = self.negotiated_version();
            self.swap_session(&mut ephemeral);
            (reply, version)
        }
    }
}

pub(crate) struct ShareRpcHandler<'a> {
    session: &'a mut GuestLinkSession,
    timeout: Duration,
}

impl<'a> ShareRpcHandler<'a> {
    pub(crate) fn new(session: &'a mut GuestLinkSession, timeout: Duration) -> Self {
        Self { session, timeout }
    }
}

impl RpcHandler for ShareRpcHandler<'_> {
    fn handle_rpc(
        &mut self,
        _session: Option<&mut SessionState>,
        message: Value,
    ) -> (Option<Value>, &'static str) {
        let reply = super::share::handle_value(self.session, self.timeout, message);
        (reply, MODERN)
    }
}

struct HttpSession {
    state: SessionState,
    last_used: Instant,
}

/// Parsed incoming HTTP/1.1 request.
struct HttpRequest {
    method: String,
    path: String,
    query: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

/// Outgoing HTTP/1.1 response.
struct HttpResponse {
    status: u16,
    content_type: &'static str,
    headers: Vec<(&'static str, String)>,
    body: Vec<u8>,
}

impl HttpResponse {
    fn empty(status: u16) -> Self {
        Self {
            status,
            content_type: "text/plain; charset=utf-8",
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    fn json(status: u16, value: &Value) -> Self {
        Self {
            status,
            content_type: "application/json",
            headers: vec![("Cache-Control", "no-store".into())],
            body: value.to_string().into_bytes(),
        }
    }

    fn text(status: u16, msg: impl Into<String>) -> Self {
        Self {
            status,
            content_type: "text/plain; charset=utf-8",
            headers: vec![("Cache-Control", "no-store".into())],
            body: msg.into().into_bytes(),
        }
    }

    fn from_oauth(resp: OAuthResponse) -> Self {
        Self {
            status: resp.status,
            content_type: resp.content_type,
            headers: resp.headers,
            body: resp.body.into_bytes(),
        }
    }

    fn with_header(mut self, name: &'static str, value: impl Into<String>) -> Self {
        self.headers.push((name, value.into()));
        self
    }
}

struct ResolvedConfig {
    local_addr: SocketAddr,
    issuer: String,
    operator_secret: Option<String>,
    generated_secret: bool,
    allowed_origins: BTreeSet<String>,
    scope_summary: String,
}

fn resolve_and_bind(config: &HttpConfig) -> Result<(TcpListener, ResolvedConfig), CliError> {
    let bind_addr = config
        .bind
        .to_socket_addrs()
        .map_err(|e| CliError::usage(format!("invalid --http address `{}`: {e}", config.bind)))?
        .next()
        .ok_or_else(|| {
            CliError::usage(format!("cannot resolve --http address `{}`", config.bind))
        })?;

    let listener = TcpListener::bind(bind_addr)
        .map_err(|e| CliError::failure(format!("failed to bind {bind_addr}: {e}")))?;
    let local_addr = listener
        .local_addr()
        .map_err(|e| CliError::failure(format!("failed to inspect bound address: {e}")))?;

    if config.no_auth && (!local_addr.ip().is_loopback() || config.public_url.is_some()) {
        return Err(CliError::usage(
            "--no-auth is only allowed on loopback addresses without --public-url",
        ));
    }

    let public_url = match config
        .public_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => {
            let parsed = validate_public_url(raw)?;
            Some(parsed)
        }
        None => None,
    };

    let issuer = match &public_url {
        Some(url) => url.as_str().trim_end_matches('/').to_owned(),
        None => {
            if local_addr.is_ipv6() {
                format!("http://[{}]:{}", local_addr.ip(), local_addr.port())
            } else {
                format!("http://{}:{}", local_addr.ip(), local_addr.port())
            }
        }
    };

    let mut allowed_origins = BTreeSet::new();
    let port = local_addr.port();
    allowed_origins.insert(format!("http://127.0.0.1:{port}"));
    allowed_origins.insert(format!("http://localhost:{port}"));
    allowed_origins.insert(format!("http://[::1]:{port}"));
    if let Some(ref url) = public_url
        && let Some(origin) = canonical_origin(url)
    {
        allowed_origins.insert(origin);
    }
    for raw in &config.allow_origins {
        let parsed = Url::parse(raw.trim())
            .map_err(|e| CliError::usage(format!("invalid --allow-origin `{raw}`: {e}")))?;
        let origin = canonical_origin(&parsed)
            .ok_or_else(|| CliError::usage(format!("invalid --allow-origin `{raw}`")))?;
        allowed_origins.insert(origin);
    }

    let (operator_secret, generated_secret) = if config.no_auth {
        (None, false)
    } else if let Some(tok) = config
        .token
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
    {
        (Some(tok.to_owned()), false)
    } else {
        let tok = random_token().map_err(CliError::failure)?;
        (Some(tok), true)
    };

    Ok((
        listener,
        ResolvedConfig {
            local_addr,
            issuer,
            operator_secret,
            generated_secret,
            allowed_origins,
            scope_summary: config.scope_summary.clone(),
        },
    ))
}

fn validate_public_url(raw: &str) -> Result<Url, CliError> {
    let url = Url::parse(raw)
        .map_err(|e| CliError::usage(format!("invalid --public-url `{raw}`: {e}")))?;
    if url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(CliError::usage(
            "--public-url must not include credentials, query parameters, or fragments",
        ));
    }
    let valid_scheme = match url.scheme() {
        "https" => url.host_str().is_some(),
        "http" => matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")),
        _ => false,
    };
    if !valid_scheme {
        return Err(CliError::usage(
            "--public-url must use https:// (or loopback http:// for local testing)",
        ));
    }
    Ok(url)
}

fn canonical_origin(url: &Url) -> Option<String> {
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?;
    let default_port = if url.scheme() == "https" { 443 } else { 80 };
    match url.port() {
        Some(p) if p != default_port => Some(format!("{}://{host}:{p}", url.scheme())),
        _ => Some(format!("{}://{host}", url.scheme())),
    }
}

/// Serves an account-scoped [`Server`] over MCP Streamable HTTP until the
/// process is interrupted.
pub fn serve_account(server: &mut Server<'_>, config: &HttpConfig) -> Result<(), CliError> {
    let (listener, resolved) = resolve_and_bind(config)?;
    announce_startup(&resolved);
    let shutdown = Arc::new(AtomicBool::new(false));
    serve_listener(listener, resolved, server, shutdown)
}

/// Serves a guest share-link session over MCP Streamable HTTP until the
/// process is interrupted.
pub fn serve_share(
    session: &mut GuestLinkSession,
    timeout: Duration,
    config: &HttpConfig,
) -> Result<(), CliError> {
    let (listener, resolved) = resolve_and_bind(config)?;
    announce_startup(&resolved);
    let mut handler = ShareRpcHandler::new(session, timeout);
    let shutdown = Arc::new(AtomicBool::new(false));
    serve_listener(listener, resolved, &mut handler, shutdown)
}

fn announce_startup(resolved: &ResolvedConfig) {
    eprintln!(
        "refmd: MCP Streamable HTTP listening on {} ({}/mcp)",
        resolved.local_addr, resolved.issuer
    );
    if let Some(ref secret) = resolved.operator_secret {
        eprintln!(
            "refmd: OAuth 2.1 metadata at {}/.well-known/oauth-protected-resource",
            resolved.issuer
        );
        if resolved.generated_secret {
            eprintln!("refmd: Bearer / OAuth approval token: {secret}");
        } else {
            eprintln!("refmd: using configured Bearer / OAuth approval token");
        }
    } else {
        eprintln!("refmd: authentication disabled (--no-auth, loopback only)");
    }
}

fn serve_listener<H: RpcHandler>(
    listener: TcpListener,
    resolved: ResolvedConfig,
    handler: &mut H,
    shutdown: Arc<AtomicBool>,
) -> Result<(), CliError> {
    listener
        .set_nonblocking(true)
        .map_err(|e| CliError::failure(format!("failed to configure listener: {e}")))?;

    let (tx, rx) = mpsc::channel::<(HttpRequest, mpsc::SyncSender<HttpResponse>)>();
    let accept_shutdown = shutdown.clone();
    let active_conns = Arc::new(AtomicUsize::new(0));
    let accept_conns = active_conns.clone();

    let acceptor = std::thread::spawn(move || {
        while !accept_shutdown.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _peer)) => {
                    if accept_conns.load(Ordering::Relaxed) >= MAX_CONCURRENT_CONNS {
                        let mut stream = stream;
                        let _ = write_http_response(
                            &mut stream,
                            &HttpResponse::text(503, "too many concurrent connections"),
                        );
                        continue;
                    }
                    let tx_clone = tx.clone();
                    let counter = accept_conns.clone();
                    counter.fetch_add(1, Ordering::Relaxed);
                    std::thread::spawn(move || {
                        handle_connection(stream, tx_clone);
                        counter.fetch_sub(1, Ordering::Relaxed);
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(15));
                }
                Err(_) => break,
            }
        }
    });

    let mut router = HttpRouter::new(handler, resolved);
    loop {
        if shutdown.load(Ordering::Relaxed) {
            break;
        }
        match rx.recv_timeout(Duration::from_millis(50)) {
            Ok((req, reply_tx)) => {
                let resp = router.route(req);
                let _ = reply_tx.send(resp);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    let _ = acceptor.join();
    Ok(())
}

struct HttpRouter<'a, H: RpcHandler> {
    handler: &'a mut H,
    oauth: Option<OAuthServer>,
    allowed_origins: BTreeSet<String>,
    sessions: BTreeMap<String, HttpSession>,
}

impl<'a, H: RpcHandler> HttpRouter<'a, H> {
    fn new(handler: &'a mut H, resolved: ResolvedConfig) -> Self {
        let oauth = resolved
            .operator_secret
            .map(|secret| OAuthServer::new(resolved.issuer, secret, resolved.scope_summary));
        Self {
            handler,
            oauth,
            allowed_origins: resolved.allowed_origins,
            sessions: BTreeMap::new(),
        }
    }

    fn route(&mut self, req: HttpRequest) -> HttpResponse {
        // Validate Origin header if present (required by MCP Streamable HTTP
        // spec to defend against DNS rebinding and cross-site browser requests).
        let cors_origin = match req.headers.get("origin") {
            Some(raw_origin) => {
                let normalized = Url::parse(raw_origin.trim())
                    .ok()
                    .and_then(|u| canonical_origin(&u));
                match normalized {
                    Some(origin) if self.allowed_origins.contains(&origin) => Some(origin),
                    _ => return HttpResponse::text(403, "origin not allowed"),
                }
            }
            None => None,
        };

        let mut resp = match (req.method.as_str(), req.path.as_str()) {
            ("OPTIONS", _) => {
                let mut r = HttpResponse::empty(204);
                r.headers.push((
                    "Access-Control-Allow-Methods",
                    "GET, POST, DELETE, OPTIONS".into(),
                ));
                r.headers.push((
                    "Access-Control-Allow-Headers",
                    "Authorization, Content-Type, Accept, MCP-Session-Id, MCP-Protocol-Version"
                        .into(),
                ));
                r.headers.push((
                    "Access-Control-Expose-Headers",
                    "MCP-Session-Id, MCP-Protocol-Version, WWW-Authenticate".into(),
                ));
                r
            }
            (
                "GET",
                "/.well-known/oauth-protected-resource"
                | "/.well-known/oauth-protected-resource/mcp",
            ) => match &self.oauth {
                Some(oauth) => HttpResponse::from_oauth(oauth.protected_resource_metadata()),
                None => HttpResponse::text(404, "OAuth disabled (--no-auth)"),
            },
            (
                "GET",
                "/.well-known/oauth-authorization-server" | "/.well-known/openid-configuration",
            ) => match &self.oauth {
                Some(oauth) => HttpResponse::from_oauth(oauth.authorization_server_metadata()),
                None => HttpResponse::text(404, "OAuth disabled (--no-auth)"),
            },
            ("POST", "/oauth/register") => match &mut self.oauth {
                Some(oauth) => HttpResponse::from_oauth(oauth.register_client(&req.body)),
                None => HttpResponse::text(404, "OAuth disabled (--no-auth)"),
            },
            ("GET", "/oauth/authorize") => match &mut self.oauth {
                Some(oauth) => HttpResponse::from_oauth(oauth.authorize_get(&req.query)),
                None => HttpResponse::text(404, "OAuth disabled (--no-auth)"),
            },
            ("POST", "/oauth/authorize") => match &mut self.oauth {
                Some(oauth) => HttpResponse::from_oauth(oauth.authorize_post(&req.body)),
                None => HttpResponse::text(404, "OAuth disabled (--no-auth)"),
            },
            ("POST", "/oauth/token") => match &mut self.oauth {
                Some(oauth) => HttpResponse::from_oauth(oauth.token_post(
                    &req.body,
                    req.headers.get("content-type").map(String::as_str),
                    req.headers.get("authorization").map(String::as_str),
                )),
                None => HttpResponse::text(404, "OAuth disabled (--no-auth)"),
            },
            ("POST", "/mcp") => self.handle_mcp_post(&req),
            ("DELETE", "/mcp") => self.handle_mcp_delete(&req),
            ("GET", "/mcp") => self.handle_mcp_get(&req),
            _ => HttpResponse::text(404, "not found"),
        };

        if let Some(origin) = cors_origin {
            resp.headers.push(("Access-Control-Allow-Origin", origin));
            resp.headers.push(("Vary", "Origin".into()));
            resp.headers.push((
                "Access-Control-Expose-Headers",
                "MCP-Session-Id, MCP-Protocol-Version, WWW-Authenticate".into(),
            ));
        }
        resp
    }

    fn require_auth(&mut self, req: &HttpRequest) -> Result<(), HttpResponse> {
        let Some(oauth) = &mut self.oauth else {
            return Ok(());
        };
        let token = req
            .headers
            .get("authorization")
            .and_then(|v| {
                v.strip_prefix("Bearer ")
                    .or_else(|| v.strip_prefix("bearer "))
            })
            .map(str::trim)
            .unwrap_or_default();
        if oauth.verify_bearer(token) {
            return Ok(());
        }
        let meta = oauth.resource_metadata_url();
        Err(HttpResponse::json(
            401,
            &json!({ "error": "unauthorized", "message": "valid Bearer token required" }),
        )
        .with_header(
            "WWW-Authenticate",
            format!("Bearer resource_metadata=\"{meta}\""),
        ))
    }

    fn handle_mcp_get(&mut self, req: &HttpRequest) -> HttpResponse {
        if let Err(unauth) = self.require_auth(req) {
            return unauth;
        }
        // Per the MCP Streamable HTTP spec, a server that does not push
        // unsolicited SSE streams returns 405 Method Not Allowed on GET /mcp.
        HttpResponse::text(405, "server does not offer an SSE stream on GET /mcp")
            .with_header("Allow", "POST, DELETE, OPTIONS")
    }

    fn handle_mcp_delete(&mut self, req: &HttpRequest) -> HttpResponse {
        if let Err(unauth) = self.require_auth(req) {
            return unauth;
        }
        self.prune_sessions();
        let Some(sid) = req
            .headers
            .get("mcp-session-id")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        else {
            return HttpResponse::text(400, "missing MCP-Session-Id header");
        };
        if self.sessions.remove(sid).is_some() {
            HttpResponse::empty(204)
        } else {
            HttpResponse::text(404, "unknown session")
        }
    }

    fn handle_mcp_post(&mut self, req: &HttpRequest) -> HttpResponse {
        if let Err(unauth) = self.require_auth(req) {
            return unauth;
        }
        self.prune_sessions();

        let parsed: Value = match serde_json::from_slice(&req.body) {
            Ok(v) => v,
            Err(e) => {
                return HttpResponse::json(
                    400,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": Value::Null,
                        "error": { "code": PARSE_ERROR, "message": format!("invalid JSON: {e}") }
                    }),
                );
            }
        };

        let messages: Vec<Value> = match parsed {
            Value::Array(items) if !items.is_empty() => items,
            Value::Object(_) => vec![parsed],
            _ => {
                return HttpResponse::json(
                    400,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": Value::Null,
                        "error": { "code": INVALID_REQUEST, "message": "expected a JSON-RPC object or non-empty array" }
                    }),
                );
            }
        };
        let is_batch = messages.len() > 1;
        let is_initialize = messages
            .iter()
            .any(|m| m.get("method").and_then(Value::as_str) == Some("initialize"));

        let incoming_sid = req
            .headers
            .get("mcp-session-id")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let mut new_sid: Option<String> = None;
        let active_sid = if let Some(sid) = incoming_sid {
            if !self.sessions.contains_key(&sid) {
                return HttpResponse::text(404, "unknown or expired MCP-Session-Id");
            }
            Some(sid)
        } else if is_initialize {
            let Ok(sid) = random_token() else {
                return HttpResponse::text(500, "failed to allocate session id");
            };
            if self.sessions.len() >= MAX_SESSIONS
                && let Some(oldest) = self
                    .sessions
                    .iter()
                    .min_by_key(|(_, s)| s.last_used)
                    .map(|(k, _)| k.clone())
            {
                self.sessions.remove(&oldest);
            }
            self.sessions.insert(
                sid.clone(),
                HttpSession {
                    state: SessionState::default(),
                    last_used: Instant::now(),
                },
            );
            new_sid = Some(sid.clone());
            Some(sid)
        } else {
            None
        };

        let mut replies = Vec::new();
        let mut protocol_version = MODERN;
        if let Some(ref sid) = active_sid
            && let Some(session) = self.sessions.get_mut(sid)
        {
            session.last_used = Instant::now();
            for msg in messages {
                let (reply, ver) = self.handler.handle_rpc(Some(&mut session.state), msg);
                protocol_version = ver;
                if let Some(r) = reply {
                    replies.push(r);
                }
            }
        } else {
            for msg in messages {
                let (reply, ver) = self.handler.handle_rpc(None, msg);
                protocol_version = ver;
                if let Some(r) = reply {
                    replies.push(r);
                }
            }
        }

        if replies.is_empty() {
            let mut resp =
                HttpResponse::empty(202).with_header("MCP-Protocol-Version", protocol_version);
            if let Some(sid) = new_sid {
                resp = resp.with_header("MCP-Session-Id", sid);
            }
            return resp;
        }

        let payload = if is_batch {
            Value::Array(replies)
        } else {
            replies.into_iter().next().unwrap_or(Value::Null)
        };

        let wants_sse_only = req
            .headers
            .get("accept")
            .map(|a| {
                let lower = a.to_ascii_lowercase();
                lower.contains("text/event-stream") && !lower.contains("application/json")
            })
            .unwrap_or(false);

        let mut resp = if wants_sse_only {
            let sse = format!("event: message\ndata: {}\n\n", payload);
            HttpResponse {
                status: 200,
                content_type: "text/event-stream",
                headers: vec![("Cache-Control", "no-store".into())],
                body: sse.into_bytes(),
            }
        } else {
            HttpResponse::json(200, &payload)
        };
        resp.headers
            .push(("MCP-Protocol-Version", protocol_version.into()));
        if let Some(sid) = new_sid {
            resp.headers.push(("MCP-Session-Id", sid));
        }
        resp
    }

    fn prune_sessions(&mut self) {
        let now = Instant::now();
        self.sessions
            .retain(|_, s| now.duration_since(s.last_used) < SESSION_IDLE_TTL);
    }
}

fn handle_connection(
    mut stream: TcpStream,
    tx: mpsc::Sender<(HttpRequest, mpsc::SyncSender<HttpResponse>)>,
) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));

    let resp = match read_http_request(&stream) {
        Ok(req) => {
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            if tx.send((req, reply_tx)).is_ok() {
                reply_rx
                    .recv_timeout(IO_TIMEOUT)
                    .unwrap_or_else(|_| HttpResponse::text(504, "request timed out"))
            } else {
                HttpResponse::text(503, "server shutting down")
            }
        }
        Err((status, msg)) => HttpResponse::text(status, msg),
    };
    let _ = write_http_response(&mut stream, &resp);
}

fn read_http_request(stream: &TcpStream) -> Result<HttpRequest, (u16, &'static str)> {
    let mut reader = BufReader::new(stream);
    read_http_request_from(&mut reader)
}

fn read_http_request_from<R: BufRead + Read>(
    reader: &mut R,
) -> Result<HttpRequest, (u16, &'static str)> {
    let mut total_header_bytes = 0usize;

    let mut request_line = String::new();
    let n = read_line_capped(reader, &mut request_line, MAX_HEADER_BYTES)
        .map_err(|_| (431, "request headers too large"))?;
    if n == 0 {
        return Err((400, "empty request"));
    }
    total_header_bytes += n;
    let request_line = request_line.trim_end_matches(['\r', '\n']);
    let mut parts = request_line.split_whitespace();
    let method = parts.next().ok_or((400, "missing HTTP method"))?.to_owned();
    let target = parts.next().ok_or((400, "missing request target"))?;
    let _version = parts.next().ok_or((400, "missing HTTP version"))?;

    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p.to_owned(), q.to_owned()),
        None => (target.to_owned(), String::new()),
    };

    let mut headers = BTreeMap::new();
    loop {
        let mut line = String::new();
        let read = read_line_capped(
            reader,
            &mut line,
            MAX_HEADER_BYTES.saturating_sub(total_header_bytes),
        )
        .map_err(|_| (431, "request headers too large"))?;
        if read == 0 {
            return Err((400, "unexpected EOF in headers"));
        }
        total_header_bytes += read;
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        let Some((name, value)) = trimmed.split_once(':') else {
            return Err((400, "malformed HTTP header"));
        };
        let key = name.trim().to_ascii_lowercase();
        if key == "content-length" && headers.contains_key("content-length") {
            return Err((400, "duplicate Content-Length header"));
        }
        headers.insert(key, value.trim().to_owned());
    }

    let has_te = headers.contains_key("transfer-encoding");
    let has_cl = headers.contains_key("content-length");
    if has_te && has_cl {
        return Err((400, "conflicting Transfer-Encoding and Content-Length"));
    }

    let is_chunked = headers
        .get("transfer-encoding")
        .is_some_and(|v| v.to_ascii_lowercase().contains("chunked"));

    let body = if is_chunked {
        read_chunked_body(reader)?
    } else if let Some(raw_len) = headers.get("content-length") {
        let len: usize = raw_len
            .parse()
            .map_err(|_| (400, "invalid Content-Length"))?;
        if len > MAX_BODY_BYTES {
            return Err((413, "request body too large"));
        }
        let mut buf = vec![0u8; len];
        reader
            .read_exact(&mut buf)
            .map_err(|_| (400, "incomplete request body"))?;
        buf
    } else {
        Vec::new()
    };

    Ok(HttpRequest {
        method,
        path,
        query,
        headers,
        body,
    })
}

fn read_line_capped<R: BufRead>(reader: &mut R, out: &mut String, cap: usize) -> Result<usize, ()> {
    let mut total = 0usize;
    loop {
        let buf = reader.fill_buf().map_err(|_| ())?;
        if buf.is_empty() {
            return Ok(total);
        }
        if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if total + take > cap {
                return Err(());
            }
            let chunk = std::str::from_utf8(&buf[..take]).map_err(|_| ())?;
            out.push_str(chunk);
            reader.consume(take);
            return Ok(total + take);
        }
        let take = buf.len();
        if total + take > cap {
            return Err(());
        }
        let chunk = std::str::from_utf8(buf).map_err(|_| ())?;
        out.push_str(chunk);
        reader.consume(take);
        total += take;
    }
}

fn read_chunked_body<R: BufRead + Read>(reader: &mut R) -> Result<Vec<u8>, (u16, &'static str)> {
    let mut body = Vec::new();
    loop {
        let mut size_line = String::new();
        let n = read_line_capped(reader, &mut size_line, 1024)
            .map_err(|_| (400, "invalid chunk header"))?;
        if n == 0 {
            return Err((400, "unexpected EOF in chunked body"));
        }
        let size_hex = size_line
            .trim_end_matches(['\r', '\n'])
            .split(';')
            .next()
            .unwrap_or_default()
            .trim();
        let chunk_len =
            usize::from_str_radix(size_hex, 16).map_err(|_| (400, "invalid chunk length"))?;
        if chunk_len == 0 {
            // Drain optional trailers until empty line.
            loop {
                let mut trailer = String::new();
                let tn = read_line_capped(reader, &mut trailer, 4096)
                    .map_err(|_| (400, "invalid chunk trailer"))?;
                if tn == 0 || trailer.trim_end_matches(['\r', '\n']).is_empty() {
                    break;
                }
            }
            break;
        }
        if body.len().saturating_add(chunk_len) > MAX_BODY_BYTES {
            return Err((413, "chunked request body too large"));
        }
        let start = body.len();
        body.resize(start + chunk_len, 0);
        reader
            .read_exact(&mut body[start..])
            .map_err(|_| (400, "incomplete chunk"))?;
        let mut crlf = [0u8; 2];
        reader
            .read_exact(&mut crlf)
            .map_err(|_| (400, "missing chunk CRLF"))?;
    }
    Ok(body)
}

fn write_http_response(stream: &mut TcpStream, resp: &HttpResponse) -> std::io::Result<()> {
    let reason = match resp.status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        302 => "Found",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "OK",
    };
    let mut head = format!(
        "HTTP/1.1 {} {reason}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
        resp.status,
        resp.content_type,
        resp.body.len()
    );
    for (k, v) in &resp.headers {
        let safe_v = v.replace(['\r', '\n'], "");
        head.push_str(&format!("{k}: {safe_v}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    stream.write_all(&resp.body)?;
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64ct::{Base64UrlUnpadded, Encoding};
    use sha2::{Digest, Sha256};

    struct MockRpc;

    impl RpcHandler for MockRpc {
        fn handle_rpc(
            &mut self,
            session: Option<&mut SessionState>,
            message: Value,
        ) -> (Option<Value>, &'static str) {
            let method = message
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let Some(id) = message.get("id").cloned() else {
                return (None, "2025-11-25");
            };
            let reply = match method {
                "initialize" => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": "2025-11-25",
                        "capabilities": { "tools": {} },
                        "serverInfo": { "name": "refmd", "version": "0.0.0" }
                    }
                }),
                "ping" => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "has_session": session.is_some() }
                }),
                _ => json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": { "code": -32601, "message": "not found" }
                }),
            };
            (Some(reply), "2025-11-25")
        }
    }

    fn raw_http(addr: SocketAddr, req: &str) -> (u16, BTreeMap<String, String>, String) {
        let mut s = TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(req.as_bytes()).unwrap();
        s.flush().unwrap();
        let mut out = Vec::new();
        s.read_to_end(&mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        let (head, body) = text.split_once("\r\n\r\n").unwrap();
        let mut lines = head.lines();
        let status: u16 = lines
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let mut headers = BTreeMap::new();
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
            }
        }
        (status, headers, body.to_owned())
    }

    #[test]
    fn streamable_http_enforces_origin_bearer_oauth_and_sessions() {
        let cfg = HttpConfig {
            bind: "127.0.0.1:0".into(),
            token: Some("test-operator-token".into()),
            no_auth: false,
            public_url: None,
            allow_origins: Vec::new(),
            scope_summary: "restricted test".into(),
        };
        let (listener, resolved) = resolve_and_bind(&cfg).unwrap();
        let addr = resolved.local_addr;
        let shutdown = Arc::new(AtomicBool::new(false));
        let stop = shutdown.clone();
        let handle = std::thread::spawn(move || {
            let mut rpc = MockRpc;
            serve_listener(listener, resolved, &mut rpc, stop).unwrap();
        });

        // 1. Missing Bearer token -> 401 with RFC 9728 WWW-Authenticate header.
        let body = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        let (status, headers, _) = raw_http(
            addr,
            &format!(
                "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            ),
        );
        assert_eq!(status, 401);
        assert!(
            headers
                .get("www-authenticate")
                .is_some_and(|v| v.contains("/.well-known/oauth-protected-resource"))
        );

        // 2. Disallowed Origin -> 403 Forbidden.
        let (status, _, _) = raw_http(
            addr,
            &format!(
                "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nOrigin: https://evil.example\r\nAuthorization: Bearer test-operator-token\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            ),
        );
        assert_eq!(status, 403);

        // 3. Full OAuth 2.1 DCR + PKCE S256 -> access token works on POST /mcp.
        let reg_body = r#"{"client_name":"Muse","redirect_uris":["https://muse.meta.ai/cb"]}"#;
        let (status, _, reg_text) = raw_http(
            addr,
            &format!(
                "POST /oauth/register HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{reg_body}",
                reg_body.len()
            ),
        );
        assert_eq!(status, 201);
        let reg_json: Value = serde_json::from_str(&reg_text).unwrap();
        let client_id = reg_json["client_id"].as_str().unwrap();

        let verifier = "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
        let challenge = Base64UrlUnpadded::encode_string(&Sha256::digest(verifier.as_bytes()));
        let auth_q = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("response_type", "code")
            .append_pair("client_id", client_id)
            .append_pair("redirect_uri", "https://muse.meta.ai/cb")
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .finish();
        let (status, _, html) = raw_http(
            addr,
            &format!("GET /oauth/authorize?{auth_q} HTTP/1.1\r\nHost: {addr}\r\n\r\n"),
        );
        assert_eq!(status, 200);
        let csrf_marker = "name=\"csrf\" value=\"";
        let csrf_start = html.find(csrf_marker).unwrap() + csrf_marker.len();
        let csrf_end = html[csrf_start..].find('"').unwrap() + csrf_start;
        let csrf = &html[csrf_start..csrf_end];

        let form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("csrf", csrf)
            .append_pair("action", "approve")
            .append_pair("passcode", "test-operator-token")
            .finish();
        let (status, headers, _) = raw_http(
            addr,
            &format!(
                "POST /oauth/authorize HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{form}",
                form.len()
            ),
        );
        assert_eq!(status, 302);
        let loc = Url::parse(headers.get("location").unwrap()).unwrap();
        let code = loc
            .query_pairs()
            .find(|(k, _)| k == "code")
            .unwrap()
            .1
            .into_owned();

        let tok_form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", "authorization_code")
            .append_pair("code", &code)
            .append_pair("client_id", client_id)
            .append_pair("redirect_uri", "https://muse.meta.ai/cb")
            .append_pair("code_verifier", verifier)
            .finish();
        let (status, _, tok_text) = raw_http(
            addr,
            &format!(
                "POST /oauth/token HTTP/1.1\r\nHost: {addr}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{tok_form}",
                tok_form.len()
            ),
        );
        assert_eq!(status, 200);
        let tok_json: Value = serde_json::from_str(&tok_text).unwrap();
        let access_token = tok_json["access_token"].as_str().unwrap();

        // 4. Initialize creates MCP-Session-Id; notification returns 202; DELETE closes session.
        let init_body = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"muse","version":"1.0"}}}"#;
        let (status, headers, init_resp) = raw_http(
            addr,
            &format!(
                "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {access_token}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{init_body}",
                init_body.len()
            ),
        );
        assert_eq!(status, 200);
        let sid = headers.get("mcp-session-id").unwrap().clone();
        assert!(init_resp.contains("\"protocolVersion\":\"2025-11-25\""));

        let notif = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
        let (status, _, _) = raw_http(
            addr,
            &format!(
                "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {access_token}\r\nMCP-Session-Id: {sid}\r\nContent-Length: {}\r\n\r\n{notif}",
                notif.len()
            ),
        );
        assert_eq!(status, 202);

        let (status, _, _) = raw_http(
            addr,
            &format!(
                "DELETE /mcp HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {access_token}\r\nMCP-Session-Id: {sid}\r\n\r\n"
            ),
        );
        assert_eq!(status, 204);

        // Terminated session returns 404.
        let (status, _, _) = raw_http(
            addr,
            &format!(
                "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {access_token}\r\nMCP-Session-Id: {sid}\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            ),
        );
        assert_eq!(status, 404);

        shutdown.store(true, Ordering::Relaxed);
        handle.join().unwrap();
    }

    #[test]
    fn refuses_no_auth_on_non_loopback_or_public_url() {
        let err = resolve_and_bind(&HttpConfig {
            bind: "127.0.0.1:0".into(),
            token: None,
            no_auth: true,
            public_url: Some("https://mcp.example.com".into()),
            allow_origins: Vec::new(),
            scope_summary: "test".into(),
        })
        .err()
        .expect("should refuse --no-auth with --public-url");
        assert!(err.message.contains("--no-auth"));
    }

    #[rstest::rstest]
    #[case::header_cap_minus_1(MAX_HEADER_BYTES - 1, Ok(()))]
    #[case::header_cap_exact(MAX_HEADER_BYTES, Ok(()))]
    #[case::header_cap_plus_1(MAX_HEADER_BYTES + 1, Err(431))]
    fn read_http_request_rejects_headers_exceeding_max_bytes(
        #[case] total_bytes: usize,
        #[case] expected: Result<(), u16>,
    ) {
        let prefix = "GET /mcp HTTP/1.1\r\nX-Pad: ";
        let suffix = "\r\n\r\n";
        let pad_len = total_bytes - prefix.len() - suffix.len();
        let raw = format!("{prefix}{}{suffix}", "a".repeat(pad_len));
        assert_eq!(raw.len(), total_bytes);
        let mut cursor = std::io::Cursor::new(raw.as_bytes());
        let res = read_http_request_from(&mut cursor);
        match expected {
            Ok(()) => assert!(
                res.is_ok(),
                "expected Ok for {total_bytes}B: {:?}",
                res.err()
            ),
            Err(code) => assert_eq!(res.err().map(|(s, _)| s), Some(code)),
        }
    }

    #[rstest::rstest]
    #[case::body_over_max(
        format!("POST /mcp HTTP/1.1\r\nContent-Length: {}\r\n\r\n", MAX_BODY_BYTES + 1),
        413
    )]
    #[case::negative_content_length(
        "POST /mcp HTTP/1.1\r\nContent-Length: -1\r\n\r\n".to_owned(),
        400
    )]
    #[case::non_numeric_content_length(
        "POST /mcp HTTP/1.1\r\nContent-Length: abc\r\n\r\n".to_owned(),
        400
    )]
    #[case::duplicate_content_length(
        "POST /mcp HTTP/1.1\r\nContent-Length: 2\r\nContent-Length: 4\r\n\r\nhi".to_owned(),
        400
    )]
    #[case::te_and_cl_smuggling(
        "POST /mcp HTTP/1.1\r\nTransfer-Encoding: chunked\r\nContent-Length: 5\r\n\r\n0\r\n\r\n".to_owned(),
        400
    )]
    #[case::truncated_body(
        "POST /mcp HTTP/1.1\r\nContent-Length: 10\r\n\r\nshort".to_owned(),
        400
    )]
    fn read_http_request_rejects_malformed_content_length_and_smuggling(
        #[case] raw: String,
        #[case] expected_status: u16,
    ) {
        let mut cursor = std::io::Cursor::new(raw.as_bytes());
        let err = read_http_request_from(&mut cursor)
            .err()
            .expect("must reject malformed/smuggled request");
        assert_eq!(err.0, expected_status);
    }

    #[test]
    fn http_router_evicts_oldest_session_at_capacity_and_prunes_expired_sessions() {
        let mut rpc = MockRpc;
        let resolved = ResolvedConfig {
            local_addr: "127.0.0.1:8787".parse().unwrap(),
            issuer: "http://127.0.0.1:8787".into(),
            operator_secret: None,
            generated_secret: false,
            allowed_origins: BTreeSet::new(),
            scope_summary: "test".into(),
        };
        let mut router = HttpRouter::new(&mut rpc, resolved);
        let init_body = br#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#.to_vec();

        // Fill table to exact MAX_SESSIONS (64).
        let mut sids = Vec::new();
        for _ in 0..MAX_SESSIONS {
            let resp = router.route(HttpRequest {
                method: "POST".into(),
                path: "/mcp".into(),
                query: String::new(),
                headers: BTreeMap::new(),
                body: init_body.clone(),
            });
            assert_eq!(resp.status, 200);
            let sid = resp
                .headers
                .iter()
                .find(|(k, _)| *k == "MCP-Session-Id")
                .unwrap()
                .1
                .clone();
            sids.push(sid);
        }
        assert_eq!(router.sessions.len(), MAX_SESSIONS);

        // Age session 0 so it is guaranteed oldest, then create 65th session -> evicts session 0.
        router.sessions.get_mut(&sids[0]).unwrap().last_used =
            Instant::now() - Duration::from_secs(60);
        let resp65 = router.route(HttpRequest {
            method: "POST".into(),
            path: "/mcp".into(),
            query: String::new(),
            headers: BTreeMap::new(),
            body: init_body,
        });
        assert_eq!(resp65.status, 200);
        assert_eq!(router.sessions.len(), MAX_SESSIONS);
        assert!(!router.sessions.contains_key(&sids[0]));

        // Idle TTL boundary: ttl - 1s stays, ttl and ttl + 1s are pruned.
        let now = Instant::now();
        router.sessions.get_mut(&sids[1]).unwrap().last_used =
            now - (SESSION_IDLE_TTL - Duration::from_secs(5));
        router.sessions.get_mut(&sids[2]).unwrap().last_used = now - SESSION_IDLE_TTL;
        router.sessions.get_mut(&sids[3]).unwrap().last_used =
            now - (SESSION_IDLE_TTL + Duration::from_secs(1));
        router.prune_sessions();
        assert!(router.sessions.contains_key(&sids[1]));
        assert!(!router.sessions.contains_key(&sids[2]));
        assert!(!router.sessions.contains_key(&sids[3]));
    }

    #[rstest::rstest]
    #[case::loopback_ipv4_allowed("http://127.0.0.1:8787", true)]
    #[case::loopback_localhost_allowed("http://localhost:8787", true)]
    #[case::evil_origin_rejected("https://evil.example", false)]
    #[case::dns_rebinding_prefix_rejected("http://127.0.0.1.evil.example:8787", false)]
    #[case::userinfo_spoof_rejected("http://localhost@evil.example:8787", false)]
    #[case::null_origin_rejected("null", false)]
    fn http_router_blocks_non_loopback_and_dns_rebinding_origins(
        #[case] origin: &str,
        #[case] allowed: bool,
    ) {
        let mut rpc = MockRpc;
        let mut allowed_origins = BTreeSet::new();
        allowed_origins.insert("http://127.0.0.1:8787".into());
        allowed_origins.insert("http://localhost:8787".into());
        let resolved = ResolvedConfig {
            local_addr: "127.0.0.1:8787".parse().unwrap(),
            issuer: "http://127.0.0.1:8787".into(),
            operator_secret: None,
            generated_secret: false,
            allowed_origins,
            scope_summary: "test".into(),
        };
        let mut router = HttpRouter::new(&mut rpc, resolved);
        let mut headers = BTreeMap::new();
        headers.insert("origin".into(), origin.into());
        let resp = router.route(HttpRequest {
            method: "OPTIONS".into(),
            path: "/mcp".into(),
            query: String::new(),
            headers,
            body: Vec::new(),
        });
        assert_eq!(resp.status == 204, allowed, "origin={origin:?}");
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig { cases: 256, ..Default::default() })]

        #[test]
        fn fuzz_http_request_parser_never_panics_and_bounds_memory(
            raw in proptest::collection::vec(proptest::prelude::any::<u8>(), 0..2048),
        ) {
            let mut cursor = std::io::Cursor::new(raw.as_slice());
            if let Ok(req) = read_http_request_from(&mut cursor) {
                proptest::prop_assert!(req.body.len() <= MAX_BODY_BYTES);
            }
        }
    }
}
