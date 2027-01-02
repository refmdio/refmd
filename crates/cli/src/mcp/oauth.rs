//! Self-hosted MCP OAuth 2.1 Authorization Server (RFC 9728, RFC 8414,
//! RFC 7591, PKCE S256) for `refmd mcp --http`.
//!
//! Enables remote MCP Custom Connectors (Meta Muse, Claude, ChatGPT, etc.) to
//! authenticate directly against a user-hosted `refmd mcp --http` instance
//! while preserving RefMD's zero-knowledge architecture: all decryption still
//! happens locally in `refmd-cli`, and approval on `/oauth/authorize` requires
//! the operator's server token (`REFMD_MCP_TOKEN` or the generated startup
//! secret) so unauthenticated visitors cannot approve their own OAuth clients.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use base64ct::{Base64, Base64UrlUnpadded, Encoding};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use url::Url;

const MAX_CLIENTS: usize = 128;
const MAX_PENDING_AUTH: usize = 64;
const MAX_AUTH_CODES: usize = 128;
const MAX_TOKENS: usize = 256;

const PENDING_TTL: Duration = Duration::from_secs(300);
const CODE_TTL: Duration = Duration::from_secs(300);
const ACCESS_TOKEN_TTL: Duration = Duration::from_secs(3600);
const REFRESH_TOKEN_TTL: Duration = Duration::from_secs(30 * 24 * 3600);
const MAX_PASSCODE_ATTEMPTS: u8 = 5;

/// Generates a 256-bit cryptographically random URL-safe token.
pub(crate) fn random_token() -> Result<String, String> {
    let key = refmd_protocol::keys::random_key()
        .map_err(|e| format!("failed to generate random token: {e}"))?;
    Ok(Base64UrlUnpadded::encode_string(key.as_slice()))
}

/// Constant-time equality comparison for secrets and PKCE challenges.
pub(crate) fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    let max_len = a.len().max(b.len());
    let mut diff = a.len() ^ b.len();
    for i in 0..max_len {
        let x = a.get(i).copied().unwrap_or(0);
        let y = b.get(i).copied().unwrap_or(0);
        diff |= usize::from(x ^ y);
    }
    diff == 0
}

#[derive(Clone, Debug)]
struct RegisteredClient {
    client_id: String,
    client_secret: Option<String>,
    client_name: String,
    redirect_uris: Vec<String>,
    created: Instant,
}

#[derive(Clone, Debug)]
struct PendingAuthorization {
    client_id: String,
    client_name: String,
    redirect_uri: String,
    code_challenge: String,
    state: Option<String>,
    scope: String,
    resource: Option<String>,
    expires: Instant,
    attempts: u8,
}

#[derive(Clone, Debug)]
struct AuthorizationCode {
    client_id: String,
    redirect_uri: String,
    code_challenge: String,
    scope: String,
    expires: Instant,
}

#[derive(Clone, Debug)]
struct AccessToken {
    expires: Instant,
}

#[derive(Clone, Debug)]
struct RefreshToken {
    client_id: String,
    scope: String,
    expires: Instant,
}

/// Response returned by OAuth endpoint handlers.
pub(crate) struct OAuthResponse {
    pub status: u16,
    pub content_type: &'static str,
    pub headers: Vec<(&'static str, String)>,
    pub body: String,
}

impl OAuthResponse {
    fn json(status: u16, value: Value) -> Self {
        Self {
            status,
            content_type: "application/json",
            headers: vec![("Cache-Control", "no-store".into())],
            body: value.to_string(),
        }
    }

    fn oauth_error(status: u16, error: &str, description: &str) -> Self {
        Self::json(
            status,
            json!({
                "error": error,
                "error_description": description,
            }),
        )
    }

    fn html(status: u16, body: String) -> Self {
        Self {
            status,
            content_type: "text/html; charset=utf-8",
            headers: vec![
                ("Cache-Control", "no-store".into()),
                ("X-Frame-Options", "DENY".into()),
                ("X-Content-Type-Options", "nosniff".into()),
                ("Referrer-Policy", "no-referrer".into()),
                (
                    "Content-Security-Policy",
                    "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'".into(),
                ),
            ],
            body,
        }
    }

    fn redirect(location: String) -> Self {
        Self {
            status: 302,
            content_type: "text/plain; charset=utf-8",
            headers: vec![
                ("Location", location),
                ("Cache-Control", "no-store".into()),
                ("Referrer-Policy", "no-referrer".into()),
            ],
            body: String::new(),
        }
    }
}

/// Global failed passcode cap within a 15-minute sliding window across all
/// authorization sessions to prevent CSRF-rotation brute-forcing.
const GLOBAL_PASSCODE_WINDOW: Duration = Duration::from_secs(15 * 60);
const GLOBAL_MAX_PASSCODE_FAILURES: usize = 15;

/// In-memory OAuth 2.1 state for one `refmd mcp --http` server process.
pub(crate) struct OAuthServer {
    issuer: String,
    resource: String,
    operator_secret: String,
    scope_summary: String,
    clients: BTreeMap<String, RegisteredClient>,
    pending: BTreeMap<String, PendingAuthorization>,
    codes: BTreeMap<String, AuthorizationCode>,
    access_tokens: BTreeMap<String, AccessToken>,
    refresh_tokens: BTreeMap<String, RefreshToken>,
    global_passcode_failures: Vec<Instant>,
}

impl OAuthServer {
    pub(crate) fn new(issuer: String, operator_secret: String, scope_summary: String) -> Self {
        let issuer = issuer.trim_end_matches('/').to_owned();
        let resource = format!("{issuer}/mcp");
        Self {
            issuer,
            resource,
            operator_secret,
            scope_summary,
            clients: BTreeMap::new(),
            pending: BTreeMap::new(),
            codes: BTreeMap::new(),
            access_tokens: BTreeMap::new(),
            refresh_tokens: BTreeMap::new(),
            global_passcode_failures: Vec::new(),
        }
    }

    pub(crate) fn resource_metadata_url(&self) -> String {
        format!("{}/.well-known/oauth-protected-resource", self.issuer)
    }

    /// Returns whether `token` matches either the static operator Bearer token
    /// or an active OAuth 2.1 access token.
    pub(crate) fn verify_bearer(&mut self, token: &str) -> bool {
        if token.is_empty() {
            return false;
        }
        if ct_eq(token.as_bytes(), self.operator_secret.as_bytes()) {
            return true;
        }
        self.prune_expired();
        let now = Instant::now();
        self.access_tokens
            .get(token)
            .is_some_and(|entry| entry.expires > now)
    }

    /// RFC 9728 Protected Resource Metadata.
    pub(crate) fn protected_resource_metadata(&self) -> OAuthResponse {
        OAuthResponse::json(
            200,
            json!({
                "resource": self.resource,
                "authorization_servers": [self.issuer],
                "bearer_methods_supported": ["header"],
                "scopes_supported": ["mcp"],
            }),
        )
    }

    /// RFC 8414 Authorization Server Metadata.
    pub(crate) fn authorization_server_metadata(&self) -> OAuthResponse {
        OAuthResponse::json(
            200,
            json!({
                "issuer": self.issuer,
                "authorization_endpoint": format!("{}/oauth/authorize", self.issuer),
                "token_endpoint": format!("{}/oauth/token", self.issuer),
                "registration_endpoint": format!("{}/oauth/register", self.issuer),
                "response_types_supported": ["code"],
                "grant_types_supported": ["authorization_code", "refresh_token"],
                "code_challenge_methods_supported": ["S256"],
                "token_endpoint_auth_methods_supported": [
                    "none",
                    "client_secret_post",
                    "client_secret_basic"
                ],
                "scopes_supported": ["mcp"],
            }),
        )
    }

    /// RFC 7591 Dynamic Client Registration (`POST /oauth/register`).
    pub(crate) fn register_client(&mut self, body: &[u8]) -> OAuthResponse {
        let Ok(payload) = serde_json::from_slice::<Value>(body) else {
            return OAuthResponse::oauth_error(
                400,
                "invalid_client_metadata",
                "registration body must be valid JSON",
            );
        };
        let Some(raw_uris) = payload.get("redirect_uris").and_then(Value::as_array) else {
            return OAuthResponse::oauth_error(
                400,
                "invalid_redirect_uri",
                "`redirect_uris` must be a non-empty array",
            );
        };
        if raw_uris.is_empty() || raw_uris.len() > 16 {
            return OAuthResponse::oauth_error(
                400,
                "invalid_redirect_uri",
                "`redirect_uris` must contain between 1 and 16 URIs",
            );
        }
        let mut redirect_uris = Vec::with_capacity(raw_uris.len());
        for item in raw_uris {
            let Some(uri) = item.as_str() else {
                return OAuthResponse::oauth_error(
                    400,
                    "invalid_redirect_uri",
                    "every redirect URI must be a string",
                );
            };
            if !is_valid_redirect_uri(uri) {
                return OAuthResponse::oauth_error(
                    400,
                    "invalid_redirect_uri",
                    "redirect URI must be https:// or loopback http:// without fragment or credentials",
                );
            }
            redirect_uris.push(uri.to_owned());
        }

        let client_name = payload
            .get("client_name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.chars().take(120).collect::<String>())
            .unwrap_or_else(|| "MCP Client".to_owned());

        let auth_method = payload
            .get("token_endpoint_auth_method")
            .and_then(Value::as_str)
            .unwrap_or("none");
        if !matches!(
            auth_method,
            "none" | "client_secret_post" | "client_secret_basic"
        ) {
            return OAuthResponse::oauth_error(
                400,
                "invalid_client_metadata",
                "unsupported token_endpoint_auth_method",
            );
        }

        let Ok(client_id) = random_token() else {
            return OAuthResponse::oauth_error(500, "server_error", "random generator failed");
        };
        let client_secret = if auth_method == "none" {
            None
        } else {
            match random_token() {
                Ok(secret) => Some(secret),
                Err(_) => {
                    return OAuthResponse::oauth_error(
                        500,
                        "server_error",
                        "random generator failed",
                    );
                }
            }
        };

        if self.clients.len() >= MAX_CLIENTS
            && let Some(oldest_id) = self
                .clients
                .iter()
                .min_by_key(|(_, c)| c.created)
                .map(|(k, _)| k.clone())
        {
            self.clients.remove(&oldest_id);
        }

        let client = RegisteredClient {
            client_id: client_id.clone(),
            client_secret: client_secret.clone(),
            client_name: client_name.clone(),
            redirect_uris: redirect_uris.clone(),
            created: Instant::now(),
        };
        self.clients.insert(client_id.clone(), client);

        let mut resp = json!({
            "client_id": client_id,
            "client_name": client_name,
            "redirect_uris": redirect_uris,
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
            "token_endpoint_auth_method": auth_method,
        });
        if let Some(secret) = client_secret {
            resp["client_secret"] = Value::String(secret);
            resp["client_secret_expires_at"] = json!(0);
        }
        OAuthResponse::json(201, resp)
    }

    /// `GET /oauth/authorize`: validates the OAuth 2.1 request and renders an
    /// approval page requiring the operator's server passcode.
    pub(crate) fn authorize_get(&mut self, query: &str) -> OAuthResponse {
        self.prune_expired();
        let params = parse_query(query);
        let get = |k: &str| params.get(k).map(String::as_str).unwrap_or_default();

        let client_id = get("client_id");
        let redirect_uri = get("redirect_uri");
        let Some(client) = self.clients.get(client_id).cloned() else {
            return OAuthResponse::html(
                400,
                render_error_page("Unknown or expired OAuth client_id."),
            );
        };
        if !client.redirect_uris.iter().any(|u| u == redirect_uri) {
            return OAuthResponse::html(
                400,
                render_error_page("redirect_uri does not match the registered client."),
            );
        }

        let state = params.get("state").filter(|s| !s.is_empty()).cloned();

        if get("response_type") != "code" {
            return redirect_oauth_error(
                redirect_uri,
                "unsupported_response_type",
                "only response_type=code is supported",
                state.as_deref(),
            );
        }

        let code_challenge = get("code_challenge");
        let code_challenge_method = get("code_challenge_method");
        if code_challenge.len() < 43
            || code_challenge.len() > 128
            || code_challenge_method != "S256"
        {
            return redirect_oauth_error(
                redirect_uri,
                "invalid_request",
                "PKCE S256 code_challenge is required",
                state.as_deref(),
            );
        }

        let resource = params.get("resource").filter(|s| !s.is_empty()).cloned();
        if let Some(ref res) = resource
            && res.trim_end_matches('/') != self.resource
            && res.trim_end_matches('/') != self.issuer
        {
            return redirect_oauth_error(
                redirect_uri,
                "invalid_target",
                "requested resource does not match this MCP server",
                state.as_deref(),
            );
        }

        let scope = params
            .get("scope")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("mcp")
            .to_owned();

        let Ok(csrf) = random_token() else {
            return OAuthResponse::html(500, render_error_page("Failed to allocate CSRF token."));
        };
        if self.pending.len() >= MAX_PENDING_AUTH
            && let Some(oldest) = self
                .pending
                .iter()
                .min_by_key(|(_, p)| p.expires)
                .map(|(k, _)| k.clone())
        {
            self.pending.remove(&oldest);
        }

        let pending = PendingAuthorization {
            client_id: client.client_id,
            client_name: client.client_name,
            redirect_uri: redirect_uri.to_owned(),
            code_challenge: code_challenge.to_owned(),
            state,
            scope,
            resource,
            expires: Instant::now() + PENDING_TTL,
            attempts: 0,
        };
        let html = render_authorize_page(&pending, &csrf, &self.scope_summary, None);
        self.pending.insert(csrf, pending);
        OAuthResponse::html(200, html)
    }

    /// `POST /oauth/authorize`: verifies the CSRF token and operator passcode,
    /// then redirects with an authorization code or `access_denied`.
    pub(crate) fn authorize_post(&mut self, body: &[u8]) -> OAuthResponse {
        self.prune_expired();
        let form = parse_query(&String::from_utf8_lossy(body));
        let csrf = form.get("csrf").map(String::as_str).unwrap_or_default();
        let action = form.get("action").map(String::as_str).unwrap_or("deny");
        let passcode = form.get("passcode").map(|s| s.trim()).unwrap_or_default();

        let Some(mut pending) = self.pending.remove(csrf) else {
            return OAuthResponse::html(
                400,
                render_error_page(
                    "Authorization session expired or already used. Please retry from your MCP client.",
                ),
            );
        };
        if pending.expires <= Instant::now() {
            return redirect_oauth_error(
                &pending.redirect_uri,
                "access_denied",
                "authorization request expired",
                pending.state.as_deref(),
            );
        }

        if action != "approve" {
            return redirect_oauth_error(
                &pending.redirect_uri,
                "access_denied",
                "user denied the authorization request",
                pending.state.as_deref(),
            );
        }

        let now = Instant::now();
        self.global_passcode_failures
            .retain(|ts| now.saturating_duration_since(*ts) < GLOBAL_PASSCODE_WINDOW);
        if self.global_passcode_failures.len() >= GLOBAL_MAX_PASSCODE_FAILURES {
            return OAuthResponse::html(
                429,
                render_error_page(
                    "Too many invalid server token attempts. Wait 15 minutes before trying again.",
                ),
            );
        }

        if !ct_eq(passcode.as_bytes(), self.operator_secret.as_bytes()) {
            self.global_passcode_failures.push(now);
            pending.attempts = pending.attempts.saturating_add(1);
            if pending.attempts >= MAX_PASSCODE_ATTEMPTS {
                return redirect_oauth_error(
                    &pending.redirect_uri,
                    "access_denied",
                    "too many invalid passcode attempts",
                    pending.state.as_deref(),
                );
            }
            let Ok(next_csrf) = random_token() else {
                return OAuthResponse::html(
                    500,
                    render_error_page("Failed to allocate CSRF token."),
                );
            };
            let html = render_authorize_page(
                &pending,
                &next_csrf,
                &self.scope_summary,
                Some("Invalid server token. Check the token printed by `refmd mcp --http`."),
            );
            self.pending.insert(next_csrf, pending);
            return OAuthResponse::html(403, html);
        }

        self.global_passcode_failures.clear();
        let Ok(code) = random_token() else {
            return redirect_oauth_error(
                &pending.redirect_uri,
                "server_error",
                "failed to issue authorization code",
                pending.state.as_deref(),
            );
        };
        if self.codes.len() >= MAX_AUTH_CODES
            && let Some(oldest) = self
                .codes
                .iter()
                .min_by_key(|(_, c)| c.expires)
                .map(|(k, _)| k.clone())
        {
            self.codes.remove(&oldest);
        }
        let redirect_uri = pending.redirect_uri.clone();
        let state = pending.state.clone();
        self.codes.insert(
            code.clone(),
            AuthorizationCode {
                client_id: pending.client_id,
                redirect_uri: pending.redirect_uri,
                code_challenge: pending.code_challenge,
                scope: pending.scope,
                expires: Instant::now() + CODE_TTL,
            },
        );
        let mut target = Url::parse(&redirect_uri).expect("validated redirect_uri");
        {
            let mut pairs = target.query_pairs_mut();
            pairs.append_pair("code", &code);
            if let Some(st) = state {
                pairs.append_pair("state", &st);
            }
        }
        OAuthResponse::redirect(target.to_string())
    }

    /// `POST /oauth/token`: exchanges an authorization code (with mandatory
    /// PKCE S256 verification) or rotates a refresh token.
    pub(crate) fn token_post(
        &mut self,
        body: &[u8],
        content_type: Option<&str>,
        authorization: Option<&str>,
    ) -> OAuthResponse {
        self.prune_expired();
        let mut params = if content_type
            .is_some_and(|ct| ct.to_ascii_lowercase().starts_with("application/json"))
        {
            match serde_json::from_slice::<Value>(body) {
                Ok(Value::Object(map)) => map
                    .into_iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k, s.to_owned())))
                    .collect(),
                _ => {
                    return OAuthResponse::oauth_error(
                        400,
                        "invalid_request",
                        "invalid JSON token request",
                    );
                }
            }
        } else {
            parse_query(&String::from_utf8_lossy(body))
        };

        if let Some((basic_id, basic_secret)) = authorization.and_then(parse_basic_auth) {
            params.entry("client_id".into()).or_insert(basic_id);
            params.entry("client_secret".into()).or_insert(basic_secret);
        }

        let grant_type = params
            .get("grant_type")
            .map(String::as_str)
            .unwrap_or_default();
        match grant_type {
            "authorization_code" => self.exchange_code(&params),
            "refresh_token" => self.exchange_refresh(&params),
            _ => OAuthResponse::oauth_error(
                400,
                "unsupported_grant_type",
                "supported grant types: authorization_code, refresh_token",
            ),
        }
    }

    fn exchange_code(&mut self, params: &BTreeMap<String, String>) -> OAuthResponse {
        let code = params.get("code").map(String::as_str).unwrap_or_default();
        let client_id = params
            .get("client_id")
            .map(String::as_str)
            .unwrap_or_default();
        let redirect_uri = params
            .get("redirect_uri")
            .map(String::as_str)
            .unwrap_or_default();
        let verifier = params
            .get("code_verifier")
            .map(String::as_str)
            .unwrap_or_default();

        // Always consume the authorization code on first use to prevent replay.
        let Some(stored) = self.codes.remove(code) else {
            return OAuthResponse::oauth_error(
                400,
                "invalid_grant",
                "authorization code is invalid or already used",
            );
        };
        if stored.expires <= Instant::now()
            || stored.client_id != client_id
            || stored.redirect_uri != redirect_uri
        {
            return OAuthResponse::oauth_error(
                400,
                "invalid_grant",
                "authorization code does not match client or redirect_uri",
            );
        }
        if let Err(resp) = self.verify_client_secret(client_id, params.get("client_secret")) {
            return resp;
        }
        if !verify_pkce_s256(verifier, &stored.code_challenge) {
            return OAuthResponse::oauth_error(
                400,
                "invalid_grant",
                "PKCE code_verifier verification failed",
            );
        }
        self.issue_token_pair(&stored.client_id, &stored.scope)
    }

    fn exchange_refresh(&mut self, params: &BTreeMap<String, String>) -> OAuthResponse {
        let token = params
            .get("refresh_token")
            .map(String::as_str)
            .unwrap_or_default();
        let client_id = params
            .get("client_id")
            .map(String::as_str)
            .unwrap_or_default();

        // Rotate refresh tokens on every use.
        let Some(stored) = self.refresh_tokens.remove(token) else {
            return OAuthResponse::oauth_error(
                400,
                "invalid_grant",
                "refresh token is invalid or expired",
            );
        };
        if stored.expires <= Instant::now() || stored.client_id != client_id {
            return OAuthResponse::oauth_error(
                400,
                "invalid_grant",
                "refresh token does not match client or has expired",
            );
        }
        if let Err(resp) = self.verify_client_secret(client_id, params.get("client_secret")) {
            return resp;
        }
        self.issue_token_pair(&stored.client_id, &stored.scope)
    }

    fn verify_client_secret(
        &self,
        client_id: &str,
        provided: Option<&String>,
    ) -> Result<(), OAuthResponse> {
        let Some(client) = self.clients.get(client_id) else {
            return Err(OAuthResponse::oauth_error(
                401,
                "invalid_client",
                "unknown client_id",
            ));
        };
        if let Some(expected) = &client.client_secret {
            let given = provided.map(String::as_str).unwrap_or_default();
            if !ct_eq(given.as_bytes(), expected.as_bytes()) {
                return Err(OAuthResponse::oauth_error(
                    401,
                    "invalid_client",
                    "invalid client_secret",
                ));
            }
        }
        Ok(())
    }

    fn issue_token_pair(&mut self, client_id: &str, scope: &str) -> OAuthResponse {
        let (Ok(access), Ok(refresh)) = (random_token(), random_token()) else {
            return OAuthResponse::oauth_error(500, "server_error", "random generator failed");
        };
        let now = Instant::now();
        if self.access_tokens.len() >= MAX_TOKENS
            && let Some(oldest) = self
                .access_tokens
                .iter()
                .min_by_key(|(_, t)| t.expires)
                .map(|(k, _)| k.clone())
        {
            self.access_tokens.remove(&oldest);
        }
        if self.refresh_tokens.len() >= MAX_TOKENS
            && let Some(oldest) = self
                .refresh_tokens
                .iter()
                .min_by_key(|(_, t)| t.expires)
                .map(|(k, _)| k.clone())
        {
            self.refresh_tokens.remove(&oldest);
        }
        self.access_tokens.insert(
            access.clone(),
            AccessToken {
                expires: now + ACCESS_TOKEN_TTL,
            },
        );
        self.refresh_tokens.insert(
            refresh.clone(),
            RefreshToken {
                client_id: client_id.to_owned(),
                scope: scope.to_owned(),
                expires: now + REFRESH_TOKEN_TTL,
            },
        );
        OAuthResponse::json(
            200,
            json!({
                "access_token": access,
                "token_type": "Bearer",
                "expires_in": ACCESS_TOKEN_TTL.as_secs(),
                "refresh_token": refresh,
                "scope": scope,
            }),
        )
    }

    fn prune_expired(&mut self) {
        let now = Instant::now();
        self.pending.retain(|_, v| v.expires > now);
        self.codes.retain(|_, v| v.expires > now);
        self.access_tokens.retain(|_, v| v.expires > now);
        self.refresh_tokens.retain(|_, v| v.expires > now);
    }
}

pub(crate) fn verify_pkce_s256(verifier: &str, challenge: &str) -> bool {
    if verifier.len() < 43
        || verifier.len() > 128
        || !verifier
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~'))
    {
        return false;
    }
    let digest = Sha256::digest(verifier.as_bytes());
    let computed = Base64UrlUnpadded::encode_string(&digest);
    ct_eq(computed.as_bytes(), challenge.as_bytes())
}

pub(crate) fn is_valid_redirect_uri(raw: &str) -> bool {
    let Ok(url) = Url::parse(raw) else {
        return false;
    };
    if url.fragment().is_some() || !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    match url.scheme() {
        "https" => url.host_str().is_some(),
        "http" => matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]")),
        _ => false,
    }
}

fn parse_query(raw: &str) -> BTreeMap<String, String> {
    url::form_urlencoded::parse(raw.as_bytes())
        .into_owned()
        .collect()
}

fn parse_basic_auth(header: &str) -> Option<(String, String)> {
    let encoded = header
        .strip_prefix("Basic ")
        .or_else(|| header.strip_prefix("basic "))?
        .trim();
    let decoded = Base64::decode_vec(encoded).ok()?;
    let text = String::from_utf8(decoded).ok()?;
    let (id, secret) = text.split_once(':')?;
    Some((id.to_owned(), secret.to_owned()))
}

fn redirect_oauth_error(
    redirect_uri: &str,
    error: &str,
    description: &str,
    state: Option<&str>,
) -> OAuthResponse {
    let Ok(mut target) = Url::parse(redirect_uri) else {
        return OAuthResponse::html(400, render_error_page(description));
    };
    {
        let mut pairs = target.query_pairs_mut();
        pairs.append_pair("error", error);
        pairs.append_pair("error_description", description);
        if let Some(st) = state {
            pairs.append_pair("state", st);
        }
    }
    OAuthResponse::redirect(target.to_string())
}

fn escape_html(raw: &str) -> String {
    raw.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn render_error_page(message: &str) -> String {
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>RefMD MCP Authorization Error</title>\
         <style>body{{font-family:system-ui,-apple-system,sans-serif;background:#0f1115;color:#f4f4f5;display:flex;align-items:center;justify-content:center;min-height:100vh;margin:0;padding:16px}}\
         .card{{max-width:440px;width:100%;background:#181b22;border:1px solid #2a2f3a;border-radius:12px;padding:24px}}\
         h1{{margin:0 0 12px;font-size:18px}}p{{margin:0;color:#d4d4d8;line-height:1.5;font-size:14px}}</style>\
         </head><body><main class=\"card\"><h1>Authorization Error</h1><p>{}</p></main></body></html>",
        escape_html(message)
    )
}

fn render_authorize_page(
    pending: &PendingAuthorization,
    csrf: &str,
    scope_summary: &str,
    error: Option<&str>,
) -> String {
    let redirect_host = Url::parse(&pending.redirect_uri)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_else(|| pending.redirect_uri.clone());
    let error_html = error
        .map(|msg| format!("<p class=\"err\">{}</p>", escape_html(msg)))
        .unwrap_or_default();
    let resource_note = pending
        .resource
        .as_deref()
        .map(|r| {
            format!(
                "<div class=\"meta\"><strong>Resource:</strong> {}</div>",
                escape_html(r)
            )
        })
        .unwrap_or_default();

    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>Authorize RefMD MCP Client</title>\
         <style>body{{font-family:system-ui,-apple-system,sans-serif;background:#0f1115;color:#f4f4f5;display:flex;align-items:center;justify-content:center;min-height:100vh;margin:0;padding:16px}}\
         .card{{max-width:460px;width:100%;background:#181b22;border:1px solid #2a2f3a;border-radius:12px;padding:24px;box-sizing:border-box}}\
         h1{{margin:0 0 8px;font-size:18px}}p{{margin:0 0 14px;color:#d4d4d8;font-size:14px;line-height:1.5}}\
         .meta{{font-size:13px;color:#a1a1aa;margin-bottom:8px;word-break:break-all}}\
         .err{{background:#3b161b;border:1px solid #7f1d1d;color:#fecaca;border-radius:8px;padding:10px 12px;font-size:13px}}\
         label{{display:block;font-size:13px;font-weight:600;margin:14px 0 6px}}\
         input[type=password]{{width:100%;box-sizing:border-box;padding:10px 12px;border-radius:8px;border:1px solid #3f4654;background:#0f1115;color:#f4f4f5;font-size:14px}}\
         .actions{{display:flex;gap:10px;margin-top:16px}}\
         button{{flex:1;padding:10px 14px;border-radius:8px;border:none;font-size:14px;font-weight:600;cursor:pointer}}\
         .approve{{background:#2563eb;color:#fff}}.deny{{background:#27272a;color:#e4e4e7}}</style>\
         </head><body><main class=\"card\">\
         <h1>Authorize {}</h1>\
         <p>This client is requesting MCP access to your local RefMD instance.</p>\
         <div class=\"meta\"><strong>Redirect host:</strong> {}</div>\
         <div class=\"meta\"><strong>Access scope:</strong> {}</div>\
         {resource_note}\
         {error_html}\
         <form method=\"POST\" action=\"/oauth/authorize\">\
         <input type=\"hidden\" name=\"csrf\" value=\"{}\">\
         <label for=\"passcode\">Server token (printed by <code>refmd mcp --http</code>)</label>\
         <input id=\"passcode\" name=\"passcode\" type=\"password\" autocomplete=\"off\" required>\
         <div class=\"actions\">\
         <button class=\"deny\" type=\"submit\" name=\"action\" value=\"deny\" formnovalidate>Deny</button>\
         <button class=\"approve\" type=\"submit\" name=\"action\" value=\"approve\">Approve</button>\
         </div></form></main></body></html>",
        escape_html(&pending.client_name),
        escape_html(&redirect_host),
        escape_html(scope_summary),
        escape_html(csrf),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oauth_dcr_pkce_authorize_token_and_refresh_flow() {
        let mut oauth = OAuthServer::new(
            "https://mcp.example.com".into(),
            "operator-secret-123".into(),
            "restricted device (read-only)".into(),
        );

        // 1. Metadata endpoints advertise RFC 9728 & RFC 8414 fields.
        let prm: Value = serde_json::from_str(&oauth.protected_resource_metadata().body).unwrap();
        assert_eq!(prm["resource"], "https://mcp.example.com/mcp");
        assert_eq!(prm["authorization_servers"][0], "https://mcp.example.com");

        let asm: Value = serde_json::from_str(&oauth.authorization_server_metadata().body).unwrap();
        assert_eq!(asm["issuer"], "https://mcp.example.com");
        assert_eq!(asm["code_challenge_methods_supported"][0], "S256");

        // 2. Reject invalid redirect URIs; register valid https client.
        let bad = oauth.register_client(
            br#"{"client_name":"Evil","redirect_uris":["http://evil.example/cb"]}"#,
        );
        assert_eq!(bad.status, 400);

        let reg = oauth.register_client(
            br#"{"client_name":"Meta Muse","redirect_uris":["https://muse.meta.ai/oauth/callback"]}"#,
        );
        assert_eq!(reg.status, 201);
        let reg_json: Value = serde_json::from_str(&reg.body).unwrap();
        let client_id = reg_json["client_id"].as_str().unwrap().to_owned();

        // 3. GET /oauth/authorize with PKCE S256 returns approval page with CSRF token.
        let verifier = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-._~";
        let challenge = Base64UrlUnpadded::encode_string(&Sha256::digest(verifier.as_bytes()));
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("response_type", "code")
            .append_pair("client_id", &client_id)
            .append_pair("redirect_uri", "https://muse.meta.ai/oauth/callback")
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", "xyz-state")
            .finish();
        let page = oauth.authorize_get(&query);
        assert_eq!(page.status, 200);
        assert!(page.body.contains("Meta Muse"));
        let csrf = oauth.pending.keys().next().unwrap().clone();

        // 4. Wrong operator passcode is rejected (403) and cannot mint a code.
        let wrong_form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("csrf", &csrf)
            .append_pair("action", "approve")
            .append_pair("passcode", "wrong-token")
            .finish();
        let denied = oauth.authorize_post(wrong_form.as_bytes());
        assert_eq!(denied.status, 403);
        let csrf2 = oauth.pending.keys().next().unwrap().clone();

        // 5. Correct operator passcode issues an authorization code.
        let ok_form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("csrf", &csrf2)
            .append_pair("action", "approve")
            .append_pair("passcode", "operator-secret-123")
            .finish();
        let redir = oauth.authorize_post(ok_form.as_bytes());
        assert_eq!(redir.status, 302);
        let loc = redir
            .headers
            .iter()
            .find(|(k, _)| *k == "Location")
            .unwrap()
            .1
            .clone();
        let parsed = Url::parse(&loc).unwrap();
        let qp: BTreeMap<String, String> = parsed.query_pairs().into_owned().collect();
        assert_eq!(qp.get("state").map(String::as_str), Some("xyz-state"));
        let code = qp.get("code").unwrap().clone();

        // 6. Exchange code with valid PKCE verifier -> access & refresh tokens.
        let token_form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", "authorization_code")
            .append_pair("code", &code)
            .append_pair("client_id", &client_id)
            .append_pair("redirect_uri", "https://muse.meta.ai/oauth/callback")
            .append_pair("code_verifier", verifier)
            .finish();
        let tok = oauth.token_post(token_form.as_bytes(), None, None);
        assert_eq!(tok.status, 200);
        let tok_json: Value = serde_json::from_str(&tok.body).unwrap();
        let access = tok_json["access_token"].as_str().unwrap().to_owned();
        let refresh = tok_json["refresh_token"].as_str().unwrap().to_owned();
        assert!(oauth.verify_bearer(&access));
        assert!(oauth.verify_bearer("operator-secret-123"));
        assert!(!oauth.verify_bearer("not-a-valid-token"));

        // 7. Replaying the authorization code fails.
        let replay = oauth.token_post(token_form.as_bytes(), None, None);
        assert_eq!(replay.status, 400);

        // 8. Refresh token rotates and invalidates the old refresh token.
        let refresh_form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", "refresh_token")
            .append_pair("refresh_token", &refresh)
            .append_pair("client_id", &client_id)
            .finish();
        let refreshed = oauth.token_post(refresh_form.as_bytes(), None, None);
        assert_eq!(refreshed.status, 200);
        let ref_json: Value = serde_json::from_str(&refreshed.body).unwrap();
        assert!(oauth.verify_bearer(ref_json["access_token"].as_str().unwrap()));
        assert_eq!(
            oauth.token_post(refresh_form.as_bytes(), None, None).status,
            400
        );
    }

    fn setup_oauth_client(oauth: &mut OAuthServer, name: &str) -> String {
        let reg = oauth.register_client(
            json!({
                "client_name": name,
                "redirect_uris": ["https://client.example/cb"]
            })
            .to_string()
            .as_bytes(),
        );
        assert_eq!(reg.status, 201);
        serde_json::from_str::<Value>(&reg.body).unwrap()["client_id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    #[test]
    fn oauth_passcode_lockout_at_max_attempts_boundary() {
        let mut oauth = OAuthServer::new(
            "https://mcp.example".into(),
            "correct-passcode".into(),
            "scope".into(),
        );
        let client_id = setup_oauth_client(&mut oauth, "LockoutTest");
        let verifier = "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
        let challenge = Base64UrlUnpadded::encode_string(&Sha256::digest(verifier.as_bytes()));
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("response_type", "code")
            .append_pair("client_id", &client_id)
            .append_pair("redirect_uri", "https://client.example/cb")
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .finish();
        assert_eq!(oauth.authorize_get(&query).status, 200);

        // Attempts 1..(MAX_PASSCODE_ATTEMPTS - 1): 4 wrong attempts keep pending challenge alive.
        for attempt in 1..MAX_PASSCODE_ATTEMPTS {
            let csrf = oauth.pending.keys().next().unwrap().clone();
            let form = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("csrf", &csrf)
                .append_pair("action", "approve")
                .append_pair("passcode", "wrong")
                .finish();
            let resp = oauth.authorize_post(form.as_bytes());
            assert_eq!(resp.status, 403, "attempt {attempt}");
            assert_eq!(
                oauth.pending.len(),
                1,
                "pending challenge must remain alive after {attempt} wrong attempts"
            );
        }

        // Exact MAX_PASSCODE_ATTEMPTS (5th wrong attempt): locks out and deletes pending challenge.
        let csrf_last = oauth.pending.keys().next().unwrap().clone();
        let wrong_final = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("csrf", &csrf_last)
            .append_pair("action", "approve")
            .append_pair("passcode", "wrong")
            .finish();
        let locked = oauth.authorize_post(wrong_final.as_bytes());
        assert_eq!(locked.status, 302);
        assert!(
            locked
                .headers
                .iter()
                .any(|(k, v)| *k == "Location" && v.contains("error=access_denied")),
            "lockout must redirect with error=access_denied"
        );
        assert!(
            oauth.pending.is_empty(),
            "pending challenge must be destroyed at MAX_PASSCODE_ATTEMPTS"
        );

        // Attempt MAX_PASSCODE_ATTEMPTS + 1 (even with the correct passcode) is rejected.
        let retry_correct = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("csrf", &csrf_last)
            .append_pair("action", "approve")
            .append_pair("passcode", "correct-passcode")
            .finish();
        assert_eq!(oauth.authorize_post(retry_correct.as_bytes()).status, 400);
    }

    #[test]
    fn oauth_pkce_s256_mismatch_rejects_and_consumes_code() {
        let mut oauth = OAuthServer::new(
            "https://mcp.example".into(),
            "secret".into(),
            "scope".into(),
        );
        let client_id = setup_oauth_client(&mut oauth, "PkceTest");
        let verifier = "valid-pkce-verifier-0123456789abcdefghijklmnopqrstuvwxyz";
        let challenge = Base64UrlUnpadded::encode_string(&Sha256::digest(verifier.as_bytes()));
        let code = "test-auth-code".to_owned();
        oauth.codes.insert(
            code.clone(),
            AuthorizationCode {
                client_id: client_id.clone(),
                redirect_uri: "https://client.example/cb".into(),
                code_challenge: challenge,
                scope: "mcp".into(),
                expires: Instant::now() + CODE_TTL,
            },
        );

        let bad_form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", "authorization_code")
            .append_pair("code", &code)
            .append_pair("client_id", &client_id)
            .append_pair("redirect_uri", "https://client.example/cb")
            .append_pair(
                "code_verifier",
                "wrong-verifier-0123456789abcdefghijklmnopqrstuvwxyz",
            )
            .finish();
        assert_eq!(
            oauth.token_post(bad_form.as_bytes(), None, None).status,
            400
        );

        // Even with the right verifier afterward, the single-use code was already consumed.
        let good_form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", "authorization_code")
            .append_pair("code", &code)
            .append_pair("client_id", &client_id)
            .append_pair("redirect_uri", "https://client.example/cb")
            .append_pair("code_verifier", verifier)
            .finish();
        assert_eq!(
            oauth.token_post(good_form.as_bytes(), None, None).status,
            400
        );
    }

    #[test]
    fn oauth_expiry_boundaries_for_pending_code_and_access_token() {
        let mut oauth = OAuthServer::new(
            "https://mcp.example".into(),
            "secret".into(),
            "scope".into(),
        );
        let now = Instant::now();
        // Access token: expires_at + 10s valid, expires_at (now) and expires_at - 1s rejected.
        oauth.access_tokens.insert(
            "tok-alive".into(),
            AccessToken {
                expires: now + Duration::from_secs(10),
            },
        );
        oauth
            .access_tokens
            .insert("tok-exact".into(), AccessToken { expires: now });
        oauth.access_tokens.insert(
            "tok-past".into(),
            AccessToken {
                expires: now - Duration::from_secs(1),
            },
        );
        assert!(oauth.verify_bearer("tok-alive"));
        assert!(!oauth.verify_bearer("tok-exact"));
        assert!(!oauth.verify_bearer("tok-past"));

        // Expired pending authorization and auth code are pruned cleanly.
        oauth.pending.insert(
            "csrf-expired".into(),
            PendingAuthorization {
                client_id: "c".into(),
                client_name: "c".into(),
                redirect_uri: "https://client.example/cb".into(),
                code_challenge: "ch".into(),
                state: None,
                scope: "mcp".into(),
                resource: None,
                expires: now - Duration::from_secs(1),
                attempts: 0,
            },
        );
        oauth.codes.insert(
            "code-expired".into(),
            AuthorizationCode {
                client_id: "c".into(),
                redirect_uri: "https://client.example/cb".into(),
                code_challenge: "ch".into(),
                scope: "mcp".into(),
                expires: now - Duration::from_secs(1),
            },
        );
        oauth.prune_expired();
        assert!(!oauth.pending.contains_key("csrf-expired"));
        assert!(!oauth.codes.contains_key("code-expired"));
    }

    #[test]
    fn oauth_evicts_oldest_client_and_token_when_tables_reach_capacity() {
        let mut oauth = OAuthServer::new(
            "https://mcp.example".into(),
            "secret".into(),
            "scope".into(),
        );
        // Fill clients to MAX_CLIENTS (128), age client 0, register 129th -> evicts client 0.
        let mut ids = Vec::new();
        for i in 0..MAX_CLIENTS {
            ids.push(setup_oauth_client(&mut oauth, &format!("C{i}")));
        }
        assert_eq!(oauth.clients.len(), MAX_CLIENTS);
        oauth.clients.get_mut(&ids[0]).unwrap().created = Instant::now() - Duration::from_secs(60);
        let _extra = setup_oauth_client(&mut oauth, "C-overflow");
        assert_eq!(oauth.clients.len(), MAX_CLIENTS);
        assert!(!oauth.clients.contains_key(&ids[0]));

        // Fill access_tokens to MAX_TOKENS (256), issue 257th -> caps at MAX_TOKENS and evicts oldest.
        let now = Instant::now();
        for i in 0..MAX_TOKENS {
            oauth.access_tokens.insert(
                format!("tok-{i}"),
                AccessToken {
                    expires: now + Duration::from_secs(60 + i as u64),
                },
            );
        }
        assert_eq!(oauth.access_tokens.len(), MAX_TOKENS);
        let resp = oauth.issue_token_pair(&ids[1], "mcp");
        assert_eq!(resp.status, 200);
        assert_eq!(oauth.access_tokens.len(), MAX_TOKENS);
        assert!(!oauth.access_tokens.contains_key("tok-0"));
    }
}
