//! Native session for a share link guest (docs/sync.md, section 9).
//!
//! Opens or initializes an isolated [`GuestEngine`] store for one share link,
//! registers or renews its guest token over HTTPS, connects to `/guest_socket`
//! on `link:{workspace}:{link}`, catches up and fetches principal account logs,
//! uploads pending attachment chunks, and submits queued edits or comments.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64ct::{Base64UrlUnpadded, Encoding};
use futures::FutureExt;
use phoenix_channel_client::{ConnectionConfig, SubscriptionEvent};
use phoenix_channel_runtime::{Payload, ReplyStatus};
use phoenix_channel_runtime_native::{
    NativeChannel, NativeConnectionConfigLoader, NativeOptions, NativeSocket,
    NativeTransportOptions,
};
use refmd_protocol::authorization::ShareLevel;
use refmd_protocol::keys::ShareLinkUrl;
use refmd_protocol::sync::{AnyObject, ObjectBatch};
use refmd_protocol::wire::{Id, decode, encode};
use serde_json::json;
use url::Url;
use zeroize::Zeroizing;

use super::http;
use crate::guest::{GuestEngine, LinkSecret};
use crate::store::{DatabaseKey, Store};
use crate::{Scope, outbox};

const RETRYABLE: [&str; 3] = ["pending", "quota", "rate_limited"];

/// A share link's level and expiry as reported by `POST /api/guests/link`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkInfo {
    pub level: ShareLevel,
    pub expires: Option<u64>,
}

/// An isolated native guest session bound to a single share link.
pub struct GuestLinkSession {
    origin: String,
    socket_url: String,
    use_tls: bool,
    engine: GuestEngine,
}

impl GuestLinkSession {
    /// Opens an existing guest store at `path` for `url`, or initializes and
    /// registers a new guest store on first use.
    pub async fn open_path(
        path: &Path,
        key: &DatabaseKey,
        url: &ShareLinkUrl,
    ) -> Result<Self, String> {
        let (origin, socket_url, use_tls) = endpoints(url);
        let store = Store::open(path, key).map_err(|error| error.to_string())?;
        let has_state = has_guest_state(&store);
        let engine = if has_state {
            let engine = GuestEngine::open(store).map_err(|error| error.to_string())?;
            if engine.workspace() != url.workspace || engine.link() != url.link {
                return Err("stored guest state does not match the share link".to_owned());
            }
            engine
        } else {
            let secret = LinkSecret::new(url.workspace, url.link, *url.secret);
            let access_token = secret.access_token().map_err(|error| error.to_string())?;
            let info = link_info(&origin, url.workspace, url.link, &access_token).await?;
            GuestEngine::create(store, &secret, info.level, info.expires)
                .map_err(|error| error.to_string())?
        };
        let mut session = Self {
            origin,
            socket_url,
            use_tls,
            engine,
        };
        if session
            .engine
            .token()
            .map_err(|error| error.to_string())?
            .is_none()
        {
            session.register().await?;
        }
        Ok(session)
    }

    /// Opens an ephemeral in-memory guest session for `url`.
    pub async fn open_in_memory(url: &ShareLinkUrl) -> Result<Self, String> {
        let (origin, socket_url, use_tls) = endpoints(url);
        let key = DatabaseKey::generate().map_err(|error| error.to_string())?;
        let store = Store::open_in_memory(&key).map_err(|error| error.to_string())?;
        let secret = LinkSecret::new(url.workspace, url.link, *url.secret);
        let access_token = secret.access_token().map_err(|error| error.to_string())?;
        let info = link_info(&origin, url.workspace, url.link, &access_token).await?;
        let engine = GuestEngine::create(store, &secret, info.level, info.expires)
            .map_err(|error| error.to_string())?;
        let mut session = Self {
            origin,
            socket_url,
            use_tls,
            engine,
        };
        session.register().await?;
        Ok(session)
    }

    pub fn engine(&self) -> &GuestEngine {
        &self.engine
    }

    pub fn engine_mut(&mut self) -> &mut GuestEngine {
        &mut self.engine
    }

    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// Registers the guest certificate (or renews its token) with the server.
    pub async fn register(&mut self) -> Result<(), String> {
        let renewal = self
            .engine
            .renewal(now_ms())
            .map_err(|error| error.to_string())?;
        let token = register_guest(
            &self.origin,
            self.engine.workspace(),
            self.engine.link(),
            self.engine.access_token(),
            &self.engine.certificate_bytes(),
            &renewal,
        )
        .await?;
        self.engine
            .set_token(&token)
            .map_err(|error| error.to_string())
    }

    /// Connects to the guest socket, catches up from the stored cursor,
    /// fetches missing principal account logs, uploads pending attachment
    /// chunks, and submits all queued outbox items.
    pub async fn sync(&mut self, timeout: Duration) -> Result<(), String> {
        if self.engine.revoked() {
            return Err("This link was turned off.".to_owned());
        }
        match tokio::time::timeout(timeout, self.sync_once()).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => {
                // Retry once after renewing the guest token in case it expired.
                self.register().await?;
                tokio::time::timeout(timeout, self.sync_once())
                    .await
                    .map_err(|_| "the server did not respond in time".to_owned())?
            }
            Err(_) => Err("the server did not respond in time".to_owned()),
        }
    }

    async fn sync_once(&mut self) -> Result<(), String> {
        let token = self
            .engine
            .token()
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "the guest has no token".to_owned())?;
        let token_for_loader = token.to_string();
        let loader: NativeConnectionConfigLoader = Arc::new(move |_| {
            let token = token_for_loader.clone();
            async move { Ok(ConnectionConfig::default().auth_token(token)) }.boxed()
        });
        let mut options = NativeOptions::default();
        if self.use_tls {
            options =
                options.transport(NativeTransportOptions::default().tls_config(http::server_tls()));
        }
        let socket = NativeSocket::spawn_with_loader(&self.socket_url, loader, options)
            .map_err(|error| error.to_string())?;
        socket.connect().await.map_err(|error| error.to_string())?;

        let result = self.run_channel(&socket).await;
        let _ = socket.shutdown().await;
        result
    }

    async fn run_channel(&mut self, socket: &NativeSocket) -> Result<(), String> {
        let workspace = self.engine.workspace();
        let link = self.engine.link();
        let cursor = self.engine.cursor().map_err(|error| error.to_string())?;
        let topic = format!("link:{}:{}", encode_id(&workspace), encode_id(&link));
        let channel = socket
            .channel(topic, json!({ "after": cursor }))
            .await
            .map_err(|error| error.to_string())?;
        let mut objects = channel.subscribe("objects");
        let mut removed = channel.subscribe("removed");
        channel
            .join()
            .await
            .map_err(|_| "This link can't be opened now.".to_owned())?;

        // Catch up until the server reports `caught_up == true`.
        loop {
            tokio::select! {
                event = objects.next() => match event {
                    Ok(SubscriptionEvent::Message(Payload::Binary(bytes))) => {
                        let batch = decode::<ObjectBatch>(&bytes)
                            .map_err(|error| format!("invalid object batch: {error}"))?;
                        let caught_up = batch.caught_up;
                        self.engine
                            .ingest(&batch)
                            .map_err(|error| error.to_string())?;
                        fetch_accounts(&mut self.engine, &channel, caught_up).await?;
                        if caught_up {
                            break;
                        }
                    }
                    Ok(SubscriptionEvent::ChannelClosed(_)) | Err(_) => {
                        return Err("This link was turned off.".to_owned());
                    }
                    _ => {}
                },
                event = removed.next() => {
                    if matches!(event, Ok(SubscriptionEvent::Message(_))) {
                        return Err("This link was turned off.".to_owned());
                    }
                }
            }
        }

        if self.engine.revoked() {
            return Err("This link was turned off.".to_owned());
        }

        // Flush any queued attachment chunks and outbox submissions.
        self.upload_chunks().await?;
        self.flush_outbox(&channel).await?;
        Ok(())
    }

    async fn upload_chunks(&mut self) -> Result<(), String> {
        let chunks = self
            .engine
            .pending_chunks()
            .map_err(|error| error.to_string())?;
        if chunks.is_empty() {
            return Ok(());
        }
        let Some(token) = self.engine.token().map_err(|error| error.to_string())? else {
            return Ok(());
        };
        for chunk in chunks {
            let url = Url::parse(&format!(
                "{}/api/guests/workspaces/{}/attachments/{}/chunks/{}",
                self.origin,
                encode_id(&chunk.workspace),
                encode_id(&chunk.attachment),
                chunk.index
            ))
            .map_err(|error| error.to_string())?;
            let auth = format!("Bearer {}", token.as_str());
            let response = http::request(
                "PUT",
                &url,
                &[("Authorization", auth.as_str())],
                Some(("application/octet-stream", &chunk.bytes)),
            )
            .await
            .map_err(|error| error.to_string())?;
            if !(200..300).contains(&response.status) {
                return Err(format!(
                    "attachment chunk upload failed with status {}",
                    response.status
                ));
            }
            self.engine
                .chunk_uploaded(chunk.attachment, chunk.index, now_ms())
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    }

    async fn flush_outbox(&mut self, channel: &NativeChannel) -> Result<(), String> {
        let scope = Scope::Workspace(self.engine.workspace());
        let queued = outbox::pending(self.engine.store().connection(), scope)
            .map_err(|error| error.to_string())?;
        for item in queued {
            let reply = channel
                .call("submit", Payload::Binary(encode(&item.submission)))
                .await
                .map_err(|error| error.to_string())?;
            if reply.status == ReplyStatus::Ok {
                outbox::remove(self.engine.store().connection(), item.id)
                    .map_err(|error| error.to_string())?;
                continue;
            }
            let reason = reply
                .deserialize::<serde_json::Value>()
                .ok()
                .and_then(|value| value["reason"].as_str().map(str::to_owned))
                .unwrap_or_else(|| "invalid".to_owned());
            if !RETRYABLE.contains(&reason.as_str()) {
                outbox::remove(self.engine.store().connection(), item.id)
                    .map_err(|error| error.to_string())?;
            }
            return Err(format!("the server refused the change ({reason})"));
        }
        Ok(())
    }
}

async fn fetch_accounts(
    engine: &mut GuestEngine,
    channel: &NativeChannel,
    caught_up: bool,
) -> Result<(), String> {
    let mut requests: Vec<(Id, u64)> = engine
        .missing_accounts()
        .map_err(|error| error.to_string())?
        .into_iter()
        .map(|account| (account, 0))
        .collect();
    if caught_up {
        requests.extend(engine.principal_record_counts());
    }
    for (account, from) in requests {
        let mut request = account.0.to_vec();
        request.extend_from_slice(&from.to_be_bytes());
        let Ok(reply) = channel
            .call("account_records", Payload::Binary(request))
            .await
        else {
            continue;
        };
        if reply.status != ReplyStatus::Ok {
            continue;
        }
        let Some(batch) =
            binary(&reply.response).and_then(|bytes| decode::<ObjectBatch>(bytes).ok())
        else {
            continue;
        };
        for stored in &batch.objects {
            if let Ok(AnyObject::AccountRecord(record)) = stored.object.parse() {
                engine
                    .add_account_record(&record)
                    .map_err(|error| error.to_string())?;
            }
        }
    }
    engine.retry_pending().map_err(|error| error.to_string())?;
    Ok(())
}

fn has_guest_state(store: &Store) -> bool {
    store
        .connection()
        .query_row(
            "SELECT 1 FROM secrets WHERE name = 'guest.link'",
            [],
            |_| Ok(()),
        )
        .is_ok()
}

fn endpoints(url: &ShareLinkUrl) -> (String, String, bool) {
    let (http_scheme, ws_scheme, use_tls) = if url.loopback_http {
        ("http", "ws", false)
    } else {
        ("https", "wss", true)
    };
    (
        format!("{http_scheme}://{}", url.host),
        format!("{ws_scheme}://{}/guest_socket", url.host),
        use_tls,
    )
}

fn encode_id(id: &Id) -> String {
    Base64UrlUnpadded::encode_string(&id.0)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

fn guest_body(workspace: Id, link: Id, access_token: &[u8; 32]) -> serde_json::Value {
    json!({
        "workspace": encode_id(&workspace),
        "link": encode_id(&link),
        "access_token": Base64UrlUnpadded::encode_string(access_token),
    })
}

fn link_error(response: &http::Response) -> String {
    let reason = response
        .json()
        .and_then(|json| json["error"].as_str().map(str::to_owned))
        .unwrap_or_default();
    match reason.as_str() {
        "revoked" => "This link was turned off by the people who shared it.".to_owned(),
        "expired" => "This link has expired.".to_owned(),
        "full" => "This link has been opened by as many people as it allows.".to_owned(),
        "registered" => "This guest's access to the link can't be renewed.".to_owned(),
        "not_found" => "This link doesn't exist, or it was copied incompletely.".to_owned(),
        _ => format!("The server answered with status {}.", response.status),
    }
}

/// Asks the server for a share link's permission level and expiry.
pub async fn link_info(
    origin: &str,
    workspace: Id,
    link: Id,
    access_token: &[u8; 32],
) -> Result<LinkInfo, String> {
    let url =
        Url::parse(&format!("{origin}/api/guests/link")).map_err(|error| error.to_string())?;
    let body = guest_body(workspace, link, access_token).to_string();
    let response = http::request(
        "POST",
        &url,
        &[],
        Some(("application/json", body.as_bytes())),
    )
    .await
    .map_err(|error| error.to_string())?;
    if response.status != 200 {
        return Err(link_error(&response));
    }
    let json = response.json().ok_or_else(|| link_error(&response))?;
    let level = match json["level"].as_str() {
        Some("view") => ShareLevel::View,
        Some("comment") => ShareLevel::Comment,
        Some("edit") => ShareLevel::Edit,
        _ => return Err(link_error(&response)),
    };
    Ok(LinkInfo {
        level,
        expires: json["expires"].as_u64(),
    })
}

/// Registers a guest certificate (or renews its token) with a share link.
pub async fn register_guest(
    origin: &str,
    workspace: Id,
    link: Id,
    access_token: &[u8; 32],
    certificate: &[u8],
    renewal: &[u8],
) -> Result<Zeroizing<String>, String> {
    let url = Url::parse(&format!("{origin}/api/guests")).map_err(|error| error.to_string())?;
    let mut body = guest_body(workspace, link, access_token);
    body["certificate"] = Base64UrlUnpadded::encode_string(certificate).into();
    body["renewal"] = Base64UrlUnpadded::encode_string(renewal).into();
    let body = body.to_string();
    let response = http::request(
        "POST",
        &url,
        &[],
        Some(("application/json", body.as_bytes())),
    )
    .await
    .map_err(|error| error.to_string())?;
    if response.status != 200 {
        return Err(link_error(&response));
    }
    response
        .json()
        .and_then(|json| {
            json["token"]
                .as_str()
                .map(|token| Zeroizing::new(token.to_owned()))
        })
        .ok_or_else(|| link_error(&response))
}

fn binary(payload: &Payload) -> Option<&[u8]> {
    match payload {
        Payload::Binary(bytes) => Some(bytes),
        Payload::Reply { response, .. } => binary(response),
        Payload::Json(_) => None,
    }
}
