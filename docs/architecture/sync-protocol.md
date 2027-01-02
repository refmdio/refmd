# Synchronization and Server API

This document specifies how clients and the server exchange data: the
connections, the objects the server stores, the messages on each channel, the
checks the server performs, and how clients bring their local state up to date.
The structures exchanged are those of the [wire format](crypto/wire-format.md).
Whether a client accepts a structure is specified in the
[authorization specification](security/authorization.md), section 7, and never
depends on the order in which the server delivers it.

## 1. Overview

- The server stores the signed and encrypted structures that clients submit,
  assigns each a position, relays it to the clients entitled to it, and deletes
  it when its retention ends. It never decrypts protected content.
- Clients keep a complete local copy of every workspace they belong to
  ([Local Storage](local-storage.md)), so that they can work offline and search on
  the device. They catch up from the last position they have seen and receive
  new objects as they are stored.
- Offline, documents open, change, and are created on the device, and their
  changes are sent and merged when the connection returns. Changes to
  membership, roles, share links, and devices are refused until then, with a
  message that they need a connection, and the panels that make them say so
  (requirement 2.4): they change who may read what, and the client then
  needs the latest authorization states and the server's checks.
- Logs, keys, and content changes travel over Phoenix Channels on one WebSocket
  connection per server. Attachment chunks travel over HTTPS.

## 2. Connections and Authentication

| Client | Authentication | Socket credential |
| --- | --- | --- |
| Web client of an account | Session cookie after login (progressively upgraded with W3C DBSC on supporting browsers) | A socket token obtained with the session |
| Native or command-line client | DPoP-bound OAuth 2.0 access token (RFC 8252, PAR RFC 9126, PKCE RFC 7636, DPoP RFC 9449, `iss` RFC 9207) | A socket token obtained with the DPoP-bound access token |
| Guest | Link access token, then guest registration (section 9) | A guest token issued at registration |

Users log in with the methods the operator enables: a password, a one-time code
sent by email, an OpenID Connect provider, GitHub OAuth2, or a passkey. An operator can also
issue a one-time login code from the server's command line to a user who has
lost every method. Login grants access to the service only, never the ability
to decrypt protected content.

A user's email address counts only once someone has proven that they receive
mail there: a user who registers with a password confirms the address with a
code sent to it before signing in, and email codes, OpenID Connect providers
that verified the address, and operators confirm it too. Confirming an address
discards a password that was set without that proof, so registering someone
else's address gains nothing. Invitations, account lookup, and account binding
apply only to confirmed users. Clients still verify the identity of a new
member themselves (threat model, section 3).

A client obtains a socket token with `POST /api/socket-token`, authenticated by
the session cookie (plus the short-lived DBSC cookie when the browser session
is device-bound) or by an `Authorization: DPoP` access token accompanied by a
fresh `DPoP` proof header (`Authorization: Bearer` is rejected). The reply is
`{"token": ..., "user": ..., "account": ..., "expires_in": ...}`, where
`account` is the identifier of the account bound to the user (section 11.1),
encoded as base64url without padding, or `null`. A socket token is valid for one hour and names the user. The client
presents it as the WebSocket subprotocol `base64url.bearer.phx.` followed by the
token encoded as base64url without padding, never in the URL, which proxies
and servers log.
The socket carries the account bound to the user when it connects.

`POST /api/sign-out-everywhere`, authenticated like `/api/socket-token`, ends
every session of the user and refuses every socket token, access token, and
refresh token issued before it, and closes the user's connections. A client
offers it when a device is removed from the account, so that the removed
device stops receiving data (threat model, N18).

`GET /api/account/auth` and `POST /api/account/password`, authenticated with
the same credential, report the user's configured sign-in methods and let a
signed-in user add or change a password.

The server authenticates users and guests, not devices. Every key a device
uses is certified in its account log, and every structure it signs names its
certificate, so the server needs no device credential to enforce access.

Connections use TLS 1.3 with hybrid post-quantum key exchange
(X25519MLKEM768, or SecP256r1MLKEM768). The native and command-line clients
offer nothing else to the server and refuse a server, or a proxy in front of
it, that does not agree to them; connections to other hosts, such as plugin
and theme addresses, prefer them and accept what those hosts offer. The web
client uses the browser's TLS. Clients use
Phoenix binary frames: event names are text, and payloads that carry protocol
data are the binary encodings defined below. Replies that report a status are
JSON objects.

### 2.1 Native and command-line clients

Native and command-line clients obtain sender-constrained access tokens with
the OAuth 2.0 authorization code flow using Pushed Authorization Requests
(RFC 9126), PKCE S256 (RFC 7636), loopback redirects (RFC 8252), Issuer
Identification (RFC 9207), and Demonstrating Proof of Possession (RFC 9449)
with server-issued `DPoP-Nonce` challenges. They are public native clients,
`refmd-desktop` and `refmd-cli`, with no client secret (and therefore do not
claim FAPI 2.0 conformance, which requires confidential client authentication).

DPoP proofs are signed with a device-local key stored in the encrypted local
database (`oauth.dpop-key`): RFC 9964 `ML-DSA-87` on production servers and
any host whose OpenSSL supports ML-DSA, or `ES384` (NIST P-384) solely as a
fallback on OpenSSL 3.0 development/CI hosts. 256-bit elliptic curves
(`ES256`, `Ed25519`, `EdDSA`) are never advertised or accepted for DPoP.

1. The client fetches `GET /.well-known/oauth-authorization-server`, generates
   a fresh DPoP key pair, binds an ephemeral loopback port, and pushes the
   authorization parameters (`response_type=code`, `client_id`,
   `redirect_uri=http://127.0.0.1:{port}/oauth/callback`, `scope=refmd offline_access`,
   `state`, `code_challenge`, `code_challenge_method=S256`, and `dpop_jkt`)
   to `POST /oauth/par` with a `DPoP` proof (retrying once if challenged with
   `use_dpop_nonce` and `DPoP-Nonce`). The server refuses direct
   `/oauth/authorize` requests that omit a PAR `request_uri`.
2. The client opens the system browser at
   `GET /oauth/authorize?client_id=...&request_uri=...`. A browser without a
   session is sent to the login page and returns to the authorization request
   after login. The user approves the request on a consent page that names the
   client and its loopback port, so that no other program on the computer
   obtains tokens silently from the browser session. The server redirects the
   browser to the loopback URI with `code`, `state`, and `iss` (RFC 9207).
   The client verifies both `state` and `iss`.
3. The client sends `POST /oauth/token` with `grant_type=authorization_code`,
   `code`, `redirect_uri`, `client_id`, and `code_verifier` together with a
   `DPoP` proof (and `DPoP-Nonce` retry), receiving a `DPoP`-typed
   `access_token` bound to `cnf.jkt`, `expires_in`, and a DPoP-bound
   `refresh_token`.
4. Every protected API request carries `Authorization: DPoP <access_token>`
   and a single-use `DPoP` proof binding `htm`, `htu`, `ath`, `jti`, and the
   server's `DPoP-Nonce`. Replayed proofs and `Bearer` requests are rejected.
5. Before the access token expires, the client sends `POST /oauth/token` with
   `grant_type=refresh_token`, `refresh_token`, `client_id`, and a `DPoP`
   proof signed by the same key. Each refresh token is single-use: the reply
   carries the next one. Presenting a spent refresh token after the one-minute
   grace window revokes the entire token family. The client therefore stores
   each rotated refresh token durably before using it or the accompanying
   access token.

Access tokens are JSON Web Tokens signed by the server with ML-DSA-87
(RFC 9964), valid for 15 minutes, bound to the client's DPoP key thumbprint
(`cnf.jkt`), and accepted only by the server's own API.

### 2.2 Browser sessions and W3C DBSC

Browser sign-in sets an encrypted, signed `HttpOnly` `SameSite=Lax` session
cookie (`_refmd_key`, `Secure` in production) backed by a revocable row in
`tokens`, and attaches a `Secure-Session-Registration` response header
(`(ES384 ES256 RS256); path="/api/dbsc/register"; challenge="..."`) as
progressive enhancement for W3C Device Bound Session Credentials (DBSC).

- **Browsers supporting DBSC** generate a device-local (TPM/Secure Enclave
  when available) key pair and call `POST /api/dbsc/register` with a
  `Secure-Session-Response` (`dbsc+jwt`) proof signing the single-use
  registration challenge. The server verifies the proof, atomically upgrades
  the session to `purpose = "dbsc"`, persists the public key in
  `dbsc_sessions`, and sets a short-lived (10-minute) signed DBSC cookie
  (`__Host-refmd_dbsc` over HTTPS, `refmd_dbsc` in HTTP development/test)
  alongside the JSON session instructions (`defer_requests: true`).
- Once upgraded, requests carrying `_refmd_key` alone without a valid
  short-lived DBSC cookie are rejected (`401`). When the 10-minute cookie
  expires, the browser calls `POST /api/dbsc/refresh` with
  `Sec-Secure-Session-Id`, receives a `403` `Secure-Session-Challenge`, signs
  the single-use challenge with the bound private key, and receives a fresh
  10-minute cookie. Signing out, revoking the session, or signing out
  everywhere causes `POST /api/dbsc/refresh` to return `{"continue": false}`
  and clear the cookie.
- **Browsers without DBSC support** ignore `Secure-Session-Registration` and
  continue authenticating with the standard session cookie unchanged.

### 2.3 Server information

`GET /api/server` needs no authentication and returns what a client needs
before signing in or creating a workspace:

```
{
  "protocol": 1,
  "server_name": "app.refmd.io",
  "capabilities": ["dag_v2", "federation_v1", "presence_v2"],
  "federation_enabled": true,
  "login_methods": ["password", "email_code", "oidc", "github", "passkey"],
  "registration": "open" | "invite_only",
  "retention": {
    "trash_days": {"min": 1, "max": 365, "default": 30},
    "history_days": {"min": 1, "max": 3650, "default": 365}
  },
  "quotas": {"workspace_bytes": null | n, "account_bytes": null | n},
  "limits": {"object_bytes": 8388608, "submission_bytes": 16777216,
             "attachment_bytes": 104857600}
}
```

`capabilities` advertises protocol features enabled on the server: `dag_v2`
(DAG-based workspaces, always enabled), `federation_v1` (decentralized
server-to-server sync), and `presence_v2` (cross-server ephemeral presence).

## 3. Stored Objects

### 3.1 Encoding

Objects and messages use the presentation language and canonical decoding
rules of the wire format, section 1.

```
enum {
    /* account scope */
    account_record(1), recovery_backup(2), enrollment_request(3),
    enrollment_response(4), enrollment_reveal(5), account_secrets(6),
    scoped_keys_delivery(7), enrollment_decline(8), account_preferences(9),
    scoped_keys_delivery_v2(10),
    /* workspace scope */
    authorization_entry(16), workspace_key_delivery(17),
    audit_key_delivery(18), resource_keys(19), resource_key_excerpt(20),
    link_keys(21), guest_certificate(22), guest_profile(23),
    guest_key_delivery(24), update_batch(25), snapshot(26),
    attachment_manifest(27), comment_event(28), audit_entry(29),
    notification(30), member_profile(31),
    /* workspace scope (v2 content-addressed key DAG) */
    authorization_entry_v2(32), workspace_key_delivery_v2(33),
    audit_key_delivery_v2(34), resource_keys_v2(35),
    resource_key_excerpt_v2(36), link_keys_v2(37), guest_profile_v2(38),
    guest_key_delivery_v2(39), update_batch_v2(40), snapshot_v2(41),
    attachment_manifest_v2(42), comment_event_v2(43), audit_entry_v2(44),
    notification_v2(45), member_profile_v2(46), resource_trash_event(47),
    resource_purge_tombstone(48)
} ObjectType;

struct {
    ObjectType type;
    opaque object<1..2^23>;             /* at most 8 MiB */
} Object;

struct {
    uint64 position;
    Timestamp stored;
    Object object;
} StoredObject;

struct { Object objects<1..2^32-1>; } Submission;
struct { StoredObject objects<0..2^32-1>; uint8 caught_up; } ObjectBatch;
```

`object` is the encoding of the structure named by `type`: the structure of the
same name in the wire format, or one of the following.

```
struct {
    AccountSecretsContext context;
    HpkeCiphertext sealed;              /* wire format, section 5.2 */
} AccountSecretsTransfer;               /* type account_secrets */
```

`resource_key_excerpt` objects are produced by the server from stored
`resource_keys` objects (section 9.3) and are never submitted.

### 3.2 Scopes and positions

Every object belongs to one account or one workspace. The server assigns each
stored object the next position of its scope: a 64-bit integer that increases
with each object stored in the scope. Positions order delivery, never
acceptance.

| Scope | Objects |
| --- | --- |
| Account | Account log records, the recovery backup, enrollment messages, account secrets transfers, deliveries to restricted devices, account preferences |
| Workspace | Authorization log entries, key deliveries, resource keys, link keys, guest certificates, profiles, and key deliveries, content changes, audit entries, notifications, member profiles |

Objects are immutable. A recovery backup with a greater `backup_sequence`
replaces the previous one. Enrollment messages and notifications are deleted
30 days after they are stored: an enrollment that has not completed by then is
started again, and notifications are kept by the devices that received them,
up to the 500 most recently stored in each workspace.
Account secrets transfers and deliveries to restricted devices are kept, so
that a device that was offline for a long time still receives them. A
notification belongs to the workspace it describes, because its acceptance
depends on that workspace's authorization log.

## 4. Channels

| Topic | Joined by | Carries |
| --- | --- | --- |
| `account:{account}` | Devices of the account | Account scope objects of the account |
| `workspace:{workspace}` | Devices of members | Workspace scope objects, account log records of the workspace's principals |
| `link:{workspace}:{link}` | Guests of the link | The workspace scope objects a guest of the link may receive, and account log records of the workspace's principals (section 9.3) |
| `resource:{workspace}:{resource}` | Members and guests with access to the resource | Presence messages (section 10) |

Identifiers in topics are encoded as base64url without padding. The server
admits a join only for principals entitled to the topic in its latest
authorization state, and closes the channels of a principal that loses that
entitlement. One connection holds at most 256 channels, of which at most 4
are joined to accounts or workspaces that do not exist yet, which clients join
only to create them.

### 4.1 Joining and catching up

The join payload is a JSON object `{"after": n}` (plus `"capabilities": ["dag_v2"]`
for v2-capable clients), where `n` is the last position of the scope that the
client has stored, or `0`. Legacy v1 clients joining or catching up on a v2
workspace are refused/stopped with `upgrade_required`, and `AccountChannel`
omits `scoped_keys_delivery_v2(10)` unless `dag_v2` is advertised. The server then
pushes `objects` events, each an `ObjectBatch` of objects with greater
positions in position order, of at most 4 MiB unless one object is larger. The
batch that brings the client up to the latest position has `caught_up` set to
1. Afterwards, every newly stored object is pushed as it is stored.

A client stores each object, together with its position, before advancing its
cursor, so an interrupted catch-up resumes without loss. Objects deleted under
retention (section 8.3) are skipped: they are no longer needed by a client
that did not receive them, because the snapshots that replace them are
delivered instead.

A join that is not allowed is refused with `{"reason": "forbidden"}`. A
device whose account was a member of the workspace at the position it joins
from, and has since been removed, is refused with what it needs to learn of
the removal instead:

```
{ "reason": "removed",
  "entries": ObjectBatch,     /* base64 */
  "accounts": [{ "account": Id /* base64url */, "records": ObjectBatch /* base64 */ }] }
```

`entries` holds the authorization log entries after the joining position up
to and including the one that removed the account, and nothing else: no
keys, content, or deliveries. `accounts` holds the account log records of the
accounts those entries name, which the device needs to verify them. The
device verifies the entries from the state it holds, without moving its
cursor, and deletes the workspace's data only if the verified log shows the
account removed ([Local Storage](local-storage.md), section 7). A device that joins
from position 0, or from a position where its account was not a member, and
an account that never was one, learn nothing beyond the refusal. On
federated workspaces where the last local member has left, the server
hard-purges workspace content while retaining signed removal proofs
(`removed_workspace_proofs`) for 30 days so offline local devices joining with
`after > 0` still receive `{"reason": "removed", ...}`.

### 4.2 Memberships

A device learns which workspaces to join from its account channel. The reply
to joining it is a JSON object `{"workspaces": [...]}` listing, as base64url
identifiers, the workspaces whose latest authorization state has the account
as a member, and the server pushes a `workspaces` event with the same object
whenever the list changes. The list is a convenience: a device verifies its
membership in the authorization log of each workspace it joins.

### 4.3 Requests

Clients push the following events and receive a reply to each.

| Event | Payload | Reply |
| --- | --- | --- |
| `submit` | `Submission` | `{"positions": [...]}`, or an error (section 6) |
| `account_records` | `struct { Id account; uint64 from; } AccountRecordsRequest` | An `ObjectBatch` of the account's records from sequence number `from` on |
| `resource` | `struct { Id resource; uint64 after; } ResourceObjectsRequest` | An `ObjectBatch` of the resource's retained objects after position `after`, of at most 4 MiB unless one object is larger, with `caught_up` set when no more remain |

`account_records` serves the account log of any principal of the workspace,
on workspace and link channels. The log of an account being invited is
returned by the lookup of section 11.3. When a principal's account log grows,
the server pushes the new records on the workspace and link channels as
`account_records` events with the same payload as the reply. `resource` lets a
client open a document before its catch-up reaches it; the client repeats it
with the last position received until `caught_up` is set.

When an authorization log entry removes the principal of a workspace or link
channel, or revokes the link, the server pushes a `removed` event with the
payload `{}` and closes the channel. For members, the client verifies the
removal and deletes local workspace data as in section 4.1
([Local Storage](local-storage.md), section 7); for guests on a revoked share link,
the client stops syncing the workspace.

## 5. Delivery to Recipients

Objects are delivered to every principal entitled to them:

| Object | Delivered to |
| --- | --- |
| Account log records | Devices of the account; principals of workspaces the account belongs to |
| Account secrets transfers, deliveries to restricted devices, account preferences | Devices of the account |
| Workspace key deliveries, audit key deliveries, notifications | Devices of the recipient account |
| Guest key deliveries | The guest named in the delivery |
| Other workspace scope objects | Devices of members, and guests as in section 9.3 |

## 6. Submitting Objects

A `Submission` lists one or more objects that the server stores atomically, in
the order given, or rejects as a whole. A client submits together the objects
that make one change, such as a key replacement entry with its workspace key
deliveries, and evaluates later objects of the submission against the state
that earlier ones produce.

The reply to a rejected submission is a JSON object with a `reason` and the
`index` of the first rejected object:

| Reason | Meaning |
| --- | --- |
| `conflict` | An authorization log entry does not follow the current last entry. The reply carries the current last `sequence`. |
| `duplicate` | A content header repeats the sequence number of an earlier object of the same signer and resource with different bytes. |
| `pending` | The object refers to a state that the server has not stored. |
| `forbidden` | The signer is not entitled to the object in the referenced state, or the connection's principal may not submit it. |
| `invalid` | The object fails to decode or verify. |
| `too_large` | The object or submission exceeds a limit (section 13). |
| `quota` | The workspace or account exceeds its storage quota. |
| `rate_limited` | The sender submitted too many notifications to the workspace recently (section 13). |

Clients keep objects rejected with `pending`, `quota`, or `rate_limited` and
submit them again later.

A client resubmits an object with exactly the same bytes after a lost reply.
The server recognizes it and replies with its original position. After a
`conflict`, the client catches up, evaluates its change again against the new
state, and submits a new entry if the change is still permitted.

## 7. Server Checks

The server evaluates every submitted object with the Rust core, against its
latest stored logs, before storing it:

- canonical decoding and the limits of section 13;
- for an account log record, the rules of the wire format, section 5, against
  the stored log, and that the record follows the last stored record;
- for an authorization log entry, the rules of the authorization
  specification, and that it follows the last stored entry;
- for every other signed object, the acceptance rules of the authorization
  specification, section 7;
- for objects with a content header, that no earlier object of the same signer
  and resource has the same header sequence number.

These checks reject malformed and unauthorized submissions early and keep the
server's stored state consistent. No security claim depends on them, because
clients evaluate every object themselves.

## 8. Content Synchronization

### 8.1 Update batches

A client sends at most one update batch per resource at a time. When an edit
occurs and no batch of that resource is awaiting its reply, the client signs
and submits a batch at once. Edits made meanwhile are collected and sent as the
next batch after the reply. A batch is signed when it is sent, so edits made
offline are signed with the states the client has verified when it reconnects.

The header sequence number is allocated per signer and resource and is
persisted before the batch is signed (storage, section 4), so that it is never
reused.

### 8.2 Snapshots

A client whose principal holds `edit` writes a snapshot of a resource when the
update batches stored since the last snapshot exceed 256 KiB, or a number of
batches between 100 and 149 that each device derives from its peer identifier
for the resource (key hierarchy, section 6.1), so that editors of one document
rarely write snapshots of the same changes. It writes one only when the server
has returned every change of its own for the resource and nothing of the
workspace waits to be sent, so that the state it encrypts holds exactly the
changes it covers. A snapshot covers, for each signer, the last header
sequence number up to which every accepted update batch of that signer was
imported or was covered by a snapshot imported before.

A client takes in an accepted snapshot of another signer by merging its state
into the document. When a batch of objects holds a snapshot together with
update batches before it that it covers, and the client does not hold the
document yet or would skip at least 20 batches, it imports the snapshot instead
of those batches. A client opens a document that the catch-up has not reached
yet by requesting the resource's objects page by page (section 4.3) and taking
them in without moving the scope's cursor.

### 8.3 Retention

The server deletes:

- update batches that the resource's base snapshot covers, once they are older
  than the workspace's history retention period;
- snapshots older than that period, other than the base snapshot, whose
  coverage the base snapshot includes;
- every object and attachment chunk of a resource that has been in the trash
  for longer than the trash retention period, and of a resource that a member
  holding `purge` purges;
- attachment chunks that no stored manifest refers to, 24 hours after they
  were uploaded;
- deleted v2 workspaces' content after a 24-hour grace period (protecting
  against concurrent higher-tier `RemoveMember`), and deleted-workspace
  tombstones after 30 days;
- expired `removed_workspace_proofs`, `federated_invites`,
  `federation_s2s_nonces`, and 7-day `federation_outbox` records.

Comment events and attachments are kept on the server as long as their
resource: a snapshot holds neither comments nor attachments, and the server
cannot see which attachments a document still embeds. (Client-side
`delete_attachment` detaches an attachment from the document's Loro
`attachments` container and deletes unreferenced local cache chunks, while
server-side chunks remain until the resource or workspace is purged.) A
deleted object keeps its position, scope, and header sequence number, so that
a replayed copy is still recognized. Note that enrollment retention covers
`enrollment_request(3)`, `enrollment_response(4)`, and `enrollment_reveal(5)`
(30 days); `enrollment_decline(8)` records are retained.

The server computes the base snapshot with the core, as clients do. Retention
periods are set in the workspace settings. The operator sets bounds and
defaults, which clients read from the server information (section 2.3) and use
when they create a workspace; the server applies a workspace's period clamped
to the bounds in force when retention runs.

### 8.4 Trash and publication

Trash state is part of a resource's encrypted metadata. On v2 workspaces,
`trash`, `restore`, and `purge` also submit signed persistent
`ResourceTrashEvent` (47) and `ResourcePurgeTombstone` (48) workspace objects
alongside `ServerRequest` channel events so trash and purge state replicate
across federated servers. A client that moves a resource to the trash or
restores it also reports this to the server, so that the server can apply the
trash retention period: the `trash` and `restore` events on the workspace
channel carry a `ServerRequest` ([Wire Format](crypto/wire-format.md), section
8.8) for that operation, signed by a device holding `delete`. The `purge`
event, with a `purge` request signed by a device holding `purge`, deletes a
resource in the trash at once. Each reply is `{}`, or an error whose reason is
`forbidden`, `expired`, `invalid_signer`, `replayed`, `pending`, or `invalid`.
The server accepts a request only from a device valid in its latest account
log and authorization state, within five minutes of the request's creation
time, and only once: it keeps the hashes of accepted requests for ten
minutes.

The server pushes the workspace's trash markers to every member as a
`trash_state` event when it joins and whenever they change:
`{"trashed": [{"resource", "since", "by"}]}`, with identifiers in base64url,
`since` in milliseconds since the epoch, and `by` the account that set the
marker. A marker is not signed, so a client holding `delete` restores a resource
the server marks as trashed whose signed metadata does not say it is in the
trash, and warns about the account that set the marker. Only resources with
stored objects can be marked.

Publication is an explicit upload of a document's Markdown text as plaintext
over HTTPS, by a member holding `publish`:

```
POST /api/publications                      { "request", "title", "markdown", "listed", "language", "slug", "site_slug", "theme" } -> { "slug", "url", "site_url" }
POST /api/publications/withdraw             { "request" }                                                                         -> 204
POST /api/publications/status               { "workspace", "resource" }                                                           -> { "url", "listed" }
GET  /api/workspaces/{workspace}/publications                                                                                     -> { "publications": [...] }
```

`request` is a base64-encoded `ServerRequest` for `publish`, whose `content`
is the SHA-384 hash of the Markdown's UTF-8 bytes, or for `withdraw`; it names
the workspace and resource and must be signed by a device holding `publish`.
Optional `slug` and `site_slug` allow custom URLs and grouping pages into a
folder/site index (`site_slug` ownership is enforced per workspace via
`publication_sites`, returning `409 slug_taken` or `422 invalid_slug` on
conflict/invalid input). `listed` (default `false`) says whether search engines
may list the page, and `language`, optional, is the publisher's interface
language as a BCP 47 tag (up to 35 characters).

The client finishes the Markdown before signing it. Relative attached images
(`./attachments/<name>` or `attachments/<name>`) are inlined as `data:` URLs.
Fenced code blocks that the client's renderer plugins draw, such as diagrams
and formulas, are drawn in a light theme and replaced by PNG images,
`![{language}: {first line}](data:image/png;base64,...)`, at twice their size,
at most 1,472 pixels wide and 16 megapixels; SVG images, such as attached SVG
files, are converted to PNG the same way, because the server's renderer keeps
only PNG, GIF, JPEG, and WebP `data:` images. A block that cannot be drawn, or
whose image would bring the Markdown beyond 4 MiB, stays as code, and the
client tells the user which blocks did. Clients without renderer plugins, such
as the command-line client, publish blocks as code.

The server renders the Markdown with `native/refmd_renderer`, without raw HTML,
and serves `/p/{slug}` (plus `/p/{slug}/feed.xml`, `/p/{slug}/og.png`,
`/p/site/{site_slug}`, `/p/site/{site_slug}/feed.xml`, and `/sitemap.xml`)
without scripts, under a strict CSP allowing no script and only `data:` and
HTTPS images, from a separate origin when configured. Republishing keeps the
existing address unless a new custom `slug` is supplied; withdrawing a
publication or purging its resource deletes it. Markdown larger than 4 MiB and
rendered pages larger than 8 MiB are refused.

`status` answers members of the workspace with the publication's address and
`listed`, and answers 404 both when the resource is not published and when
the caller is not a member, so that others learn nothing. Identifiers are
base64url without padding.

### 8.5 Document contents

Each resource is one Loro document, so that every client reads and merges
the others' changes in the same way. Its root containers are:

| Container | Type | Contents |
| --- | --- | --- |
| `meta` | Map | `title` (string); `type` (string: `markdown`, `folder`, or a plugin's type); `parent` (the 16-byte identifier of the containing folder, absent at the top level); `trashed` (milliseconds since the epoch, while in the trash); `tags` (a mergeable map whose keys are the tags) |
| `body` | Text | The Markdown text of a document |
| `plugins` | Map | Data that plugins keep in the resource, as JSON text by plugin |
| `attachments` | Map | Relative attachment paths (`attachments/<name>`) mapped to their 16-byte attachment identifiers |

The `tags` map is created as a mergeable child container, so that devices
that tag a document for the first time at once share one map, and a tag added
on one device and removed on another resolves like any other map key. A tag is
letters, digits, `_`, `-`, and `/`, without `#`, and not only digits.

Markdown in a body refers to other resources with two kinds of link:

- `refmd://items/{workspace}/{item}`, with both identifiers in base64url
  without padding, links to a document or folder. It names the item by its
  identifier, so links survive renames and moves. Text after `#` names a
  heading. Clients list, for each document, the documents of the same
  workspace that link to it.
- `attachment:{id}` or a relative path (`./attachments/<name>`, resolved via
  the `attachments` container) embeds or links to an attachment of the document
  (section 12).

Clients show any other link only as the user's own decision to follow it, and
draw images only from attachments (threat model, C11).

## 9. Share Links and Guests

### 9.1 Opening a link

A browser that opens a share link derives the link values from the secret in
the URL fragment (key hierarchy, section 7). Its guest certificate states the
link's level and expiry, which the browser cannot read before it is
registered, so it first asks for them:

```
POST /api/guests/link
{ "workspace": ..., "link": ..., "access_token": ... }
→ { "level": "view" | "comment" | "edit", "expires": ... }
```

The server answers if the access token's hash matches the link, the link is
not revoked, and its expiry has not passed by the server's clock. A server
that states another level only makes the certificate invalid: every client
checks the certificate against the link in the authorization log. The browser
then creates its guest keys and certificate, and registers over HTTPS:

```
POST /api/guests
{ "workspace": ..., "link": ..., "access_token": ..., "certificate": ... }
```

The server registers the guest under the same checks, and if its guest limit
is not reached. It then stores the guest certificate as a workspace object
and returns a guest token, with which the browser joins
`link:{workspace}:{link}` on the guest socket. Guest tokens expire after seven
days; a registered guest registers the same certificate again for a new token,
which takes no further place within the limit, by adding `"renewal"`: a
`GuestRenewal` (wire format, section 7.3) naming its certificate, link, and
workspace, created within five minutes of the server's clock, and signed with
the signing key of its certificate. The server accepts each renewal once.
Without a valid renewal, registering a certificate that is already registered
fails with 403 `registered`: certificates are visible to members and other
guests, so a certificate alone does not identify its guest, and only the
holder of the guest's key, not of an old token, renews its registration.

### 9.2 Keys for guests

When a resource covered by a link gets a new key version, the client that
creates it also wraps the version for each link that covers the resource and is
not revoked, and seals it to each registered guest of those links, in the same
submission.

### 9.3 What guests receive

A guest receives:

- the authorization log and the account log records of the workspace's
  principals, which it needs to verify signers;
- the link keys of its link;
- for every resource that the link keys of its link cover, an excerpt of each
  resource key batch that names the resource, the resource's content changes,
  and the link keys, guest certificates, and profiles of every link that covers
  the resource;
- the guest key deliveries addressed to it.

The authorization log and account logs show guests the identifiers and public
keys of the workspace's members and the permissions of its roles, but no names
or other protected content. The link keys of other links let a guest verify
that the guests of those links may change the resources it reads; they show
the identifiers and key versions of the resources those links cover, whose
keys stay wrapped under the other links' wrapping keys.

On the link channel, guests submit only guest profiles, update batches,
snapshots, attachment manifests, comment events, audit entries, and
notifications; the core then checks that each is within the guest's link. Guest
certificates are stored only
through registration (section 9.1), on no channel, and resource key excerpts
only by the server.

## 10. Presence

A client with a document open joins its `resource` topic and pushes `presence`
events carrying a `PresenceMessageV2` (bound to `resource_key_id`,
`refmd.v2.presence`; or legacy `PresenceMessage`, [Wire Format](crypto/wire-format.md),
section 8.5), whose state is its caret and selection in the document. The
server relays each message to other clients joined to the topic—and on
federated v2 workspaces across participating servers via
`PUT /_refmd/federation/v1/presence`—storing nothing. It relays at most 20
messages per second from one connection, each of at most 16 KiB, and drops the
rest. It closes the channel with a `removed` event when the principal loses
access to the resource.

## 11. Accounts and Devices

### 11.1 Creating an account

After registering with a login method, the first client of an account creates
the account identity key, the device certification key, its device keys, the
account encryption key, and the recovery key, and submits on the account
channel, in one submission: the authority record, its device certificate, the
account encryption key record, the recovery key record, and the recovery
backup.

A user is bound to at most one account identifier, and an account identifier to
at most one user:

- A user without a binding may join the account channel of a new identifier:
  one that has no stored objects and is bound to no user. The first submission
  the server stores on that channel binds the user to the identifier.
- A bound user joins only the channel of its own account, except that it may
  join a new identifier with the join payload `{"reset": true}` to reset its
  account (key hierarchy, section 2.7). The first stored submission then binds
  the user to the new identifier instead. A client that created such an
  account keeps adding `"reset": true` to its account channel joins until a
  socket token names the new account.
- Workspace and resource channels admit only sockets that carry an account.
  After the binding changes, the client obtains a new socket token and
  reconnects.

### 11.2 Adding a device

The new device signs in to the account and joins the account channel with
`{"full": false}`; full devices join it with `{"full": true}`. Then, in real
time (key hierarchy, section 2.5):

1. The new device submits its `EnrollmentRequest`. The server refuses it with
   `invalid` if its `created` is more than five minutes from the server's
   clock, and with `rate_limited` beyond five requests to the account in ten
   minutes or twenty in a day. A stored request reaches every connected
   device of the account at once, as every stored object does (section 4); a
   device that connects later receives it when it catches up.
2. Each full device that receives a request that no full device has answered
   submits an `EnrollmentResponse` at once.
3. The new device submits its `EnrollmentReveal` for the first valid
   response. Every full device then shows the request's prompt with its
   emoji.
4. The full device whose user approves submits the new device's certificate
   with an `AccountSecretsTransfer`, or, for limited access, with the
   delivery of its keys (section 5). A full device whose user denies
   submits an `EnrollmentDecline`.

Ten minutes after the server stored a request, it pushes an
`enrollment_expired` event with the request's hash to the account's devices,
which close its prompt; devices also let a request expire by the time it was
stored, since the server does not keep pending expiries across restarts. Each
device joined to the account channel receives a `devices_online` event with
the number of connected full devices, as they state, when it joins and
whenever a device joins or leaves, so that the new device can tell the user
whether a device is available to approve it or the recovery key is needed.

The new device accepts the account secrets only if the keys generated from
their seeds are the current device certification key and account encryption key
of the account log. Enrollment messages are deleted 30 days after they are
stored (section 3.2).

### 11.3 Inviting a member

A member holding `manage_members` in a workspace can invite one address or many
at once, each with the role chosen for the batch. Adding a member never waits
for the inviter and the invitee to be online together, or for them to compare
anything: the identity of an added account is trusted on first use (threat
model, N8), and users can verify it at any time afterwards (key hierarchy,
section 3).

For each address, the client looks up its account with
`GET /api/accounts?email=...&workspace=...`, which returns
`{"account": ..., "log": ...}`, where `log` is an `ObjectBatch` of the
account's log records encoded as base64, or 404 if no confirmed user with that
address is bound to an account, and 403 if the caller may not add members to
the workspace.

- **An address with an account.** The client verifies the log and submits the
  entry that adds the member, together with the delivery of the current
  workspace key to the member's account encryption key. If the device knew the
  address as another account's, as after an account reset, it says so.
- **An address without an account.** The client signs an `Invitation` (wire
  format, section 8.9) naming the address and the role, and sends it with
  `POST /api/invitations` and the JSON body
  `{"workspace": ..., "invitation": ...}`, the invitation encoded as base64url
  without padding. The server accepts it if it is valid and signed for the
  caller's own account (authorization, section 7), holds it, and emails the
  address, at most five times an hour per address. A later invitation of the
  same address to the same workspace replaces the earlier one. The reply is
  202, 403 if the caller may not add members, or 400 if the invitation is not
  valid.

When the invitee's first client creates its account, the server pushes an
`invitation_accepted` event with the email address, the new account identifier,
the workspace, and the signed invitation to the account channels of every
member who holds `manage_members` in the workspace's latest state, and repeats
it whenever such an account joins its channel, until the account is a member.
Every device that receives it and may add members checks the invitation
against the workspace's authorization log, looks up the address to obtain the
account's log, and adds the account with the invitation's role, without a
prompt. When two devices add the same account at once, the authorization log
accepts one entry; the other device finds the account added when it builds its
entry again, and drops it. The server forgets the invitation once the account
is a member, or when a member holding `manage_members` sends
`dismiss_invitation` with the email address and the workspace, as a device
does for an invitation that has expired or whose inviter may no longer give
its role. Additions appear in the audit log as the adding member's.

Members holding `manage_members` list the invitations the server holds for a
workspace with `GET /api/invitations?workspace=...`, which returns
`{"invitations": [{"email", "invitation", "accepted"}]}`, each with its signed
invitation and whether the address has an account, or 403. Clients check each
invitation and show the address, the role, when and by whom it was signed,
and whether it expired; cancelling one sends `dismiss_invitation`.

The account channel of an invited account receives `invitations_waiting` with
`{"count": n}`: the number of its accepted invitations to workspaces it is not
a member of yet, when it joins and whenever the number changes. It says
nothing else about them, and lets the client tell the user that a workspace
will follow while it has none. When
registration is restricted to invited users, a pending invitation also admits
its email address to register.

The server decides which account an address belongs to, as the address's
login proves to it; it cannot invite anyone, choose a role, or add a member,
because invitations and entries are signed by members' devices.

### 11.4 Decentralized handles and cross-server invitations

When decentralized server-to-server sync (`federation_v1`) and v2 workspaces
(`dag_v2`) are enabled on two independent RefMD servers, members of a v2
workspace can collaborate directly across servers without any central
directory or relay.

- **Opt-in handles (`@localpart:server_name`).** Email addresses identify users
  only within a single server. To receive invitations from other RefMD servers,
  a user optionally registers a server-unique local handle (3–32 lowercase
  ASCII characters `[a-z0-9._-]`, starting and ending with a letter or digit,
  no consecutive dots `..`, excluding reserved names such as `admin`, `root`,
  `system`, `postmaster`, `security`, `abuse`, `support`, `noreply`, `refmd`,
  `federation`, `server`) either during initial account setup or in
  **Settings → Devices / Account**:
  - `GET /api/account/handle` returns the caller's current handle,
    `server_name`, and `federation_enabled`.
  - `GET /api/account/handle/available?handle=<localpart>` checks whether a
    localpart is valid and unused on the caller's server (requires an
    authenticated session, rate-limited, and permitted before initial account
    binding so setup screens can give live feedback).
  - `POST /api/account/handle` with `{"handle": "<localpart>"}` claims or
    updates the handle (`409` with `{"error": "handle_taken"}` if taken on that
    server).
  - `GET /api/accounts?handle=...&workspace=...` resolves a local or remote
    handle for workspace invitation.
- **Two-stage consent-first invitations.** Entering `@<handle>:<server>` in a
  v2 workspace's member panel resolves the remote account's signed log over
  server-to-server HTTPS and sends a signed `FederatedInvite`
  (`POST /api/federated-invites`) to the invitee's server (capped at 200
  pending invites per user and 10 per origin server; notifies connected clients
  via `federated_invite_received` on `AccountChannel`). The invitee's client
  lists pending external invitations (`GET /api/federated-invites`) and either
  accepts—signing an `AuthorizationEntryV2(AcceptInvite)` and submitting
  `{"accept_entry": "<base64>"}` to `POST /api/federated-invites/:id/accept`,
  which the invitee's server forwards to
  `POST /_refmd/federation/v1/workspaces/:workspace/join` to append
  `AcceptInvite` to the workspace DAG and fetch initial state—or declines
  locally (`POST /api/federated-invites/:id/decline`, sending nothing back to
  the remote server). An authorized member's device then delivers the encrypted
  `WorkspaceKeyDeliveryV2`.
- **Peer replication, discovery, and policy.** Participating servers discover
  each other via `GET /.well-known/refmd/server` (single-hop delegation) and
  `GET /.well-known/refmd/client`, verify ML-DSA-87 server signing keys via
  `GET /_refmd/key/v1/server` (TOFU key pinning with signed
  `KeyRotationAttestation`), enforce static allowlist/denylist plus the dynamic
  database-backed federation blocklist (`Refmd.Federation.Blocklist`), and
  replicate encrypted DAG entries, missing-entry backfills, attachment chunks,
  and ephemeral presence updates over `Refmd-S2S` signed
  `/_refmd/federation/v1/*` requests. Servers never receive plaintext content
  or workspace keys.
- **Auxiliary HTTP APIs.** Authenticated clients also use `/api/account/*`
  (usage, sessions, passkeys, email/password management, account deletion),
  `/api/invitations/resend`, `/api/account/invitations*`, optional Web Push
  registration (`/api/push/vapid-key`, `/api/push/subscriptions`), and the
  zero-knowledge Git relay (`/api/git-relay/token`, `/api/git-relay/connect`).
- **Automatic legacy workspace rebuild migration.** When an owner's full device
  catches up on a workspace that still contains legacy linear-log entries, it
  automatically prefetches any missing documents and attachment chunks, rebuilds
  the workspace as a fresh DAG workspace preserving documents, folders,
  attachments, comments, trash states, members, roles, Git Sync configuration,
  and restricted-device scopes, and deletes the legacy workspace only after the
  rebuilt workspace finishes syncing to the server. Legacy share-link URLs are
  invalidated because the rebuilt workspace receives a new workspace identifier.

## 12. Attachments

Attachment chunks are uploaded and downloaded over HTTPS with the socket
credential (for members) or the guest credential (for guests):

```
PUT /api/workspaces/{workspace}/attachments/{attachment}/chunks/{index}
GET /api/workspaces/{workspace}/attachments/{attachment}/chunks/{index}
PUT /api/guests/workspaces/{workspace}/attachments/{attachment}/chunks/{index}
GET /api/guests/workspaces/{workspace}/attachments/{attachment}/chunks/{index}
```

The body of a chunk is the encoding of its `AeadCiphertext`. After uploading
every chunk, the client submits the attachment manifest. The server accepts the
manifest only if it has stored `chunk_count` chunks whose `AttachmentChunks`
hash equals the manifest's `chunks`, and deletes chunks that no manifest refers
to after 24 hours. Downloads may redirect to object storage.

## 13. Limits

| Limit | Value |
| --- | --- |
| One object | 8 MiB |
| One submission | 16 MiB |
| One attachment chunk | 1 MiB of plaintext |
| One attachment | 100 MiB by default (`REFMD_MAX_ATTACHMENT_MB`, in at most 100 chunks) |
| Presence messages | 20 per second per connection |
| Notifications | 200 per minute and 1,000 per hour from one member or guest to one workspace |

Operators configure storage quotas per workspace and per account. A
workspace's usage is the size of its retained objects and attachment chunks;
an account's usage is that of its account scope and of every workspace
attributed to it (if the original creator leaves or is demoted, workspace quota
attribution transfers deterministically to the lexicographically smallest
remaining owner). Submissions or chunk uploads that exceed either quota are
rejected with `quota`, except v2 control-plane objects (`32, 33, 34, 35, 37, 47, 48`)
and S2S-replicated `AccountRecord`s, which are exempt so membership and key
rotation cannot deadlock.

## 14. Data Visible to the Server

In addition to the server-visible metadata listed in the
[Threat Model](security/threat-model.md), section 1.4, this protocol exposes
each stored object's type, size, scope, resource, and signer certificate hash,
trash markers, share-link resource coverage, federated handle/peer replication
metadata, and optional Web Push / Git relay routing metadata.

## 15. Rationale

**One stream per scope.** A single position per account or workspace gives
every client a simple resumable cursor, and lets the server delete objects
under retention without breaking it. Because acceptance does not depend on
order, the server's order matters only for efficiency.

**Complete local copies.** Search runs on the client and documents open
offline, so every client needs every document of its workspaces. Opening a
document that the catch-up has not reached yet is served by a per-resource
request.

**Atomic submissions.** A change such as a key replacement consists of an
entry and the deliveries that make it usable. Storing them together means no
client sees the entry without the keys it needs.

**Attachments over HTTPS.** Chunks up to 1 MiB and attachments up to 100 MiB
are better served by resumable HTTP transfers and object storage than by the
channel that carries small, latency-sensitive changes.
