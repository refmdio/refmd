# Threat Model and Security Claims

This document defines what RefMD protects, against whom, and what it does not
protect. The cryptographic protocol and algorithm specifications must satisfy
every claim stated here, and must not be described as providing protection that
this document lists as not protected.

## 1. System Model

### 1.1 Components

- **Client.** The native desktop application, web application, or `refmd`
  command-line / MCP client. Clients perform all encryption, decryption,
  signing, and signature verification of protected content.
- **Server (and federated peers).** Stores encrypted content and encrypted key
  material, relays changes between clients (and across federated peer servers
  over ML-DSA-87 signed S2S HTTPS), enforces access control and resource limits,
  and serves the web application. No server ever receives plaintext of
  protected content or the keys that decrypt it.
- **Storage.** The database, object storage, and backups used by the server.
- **Operator.** Whoever runs the server and its storage, including the owner of
  a self-hosted deployment.

### 1.2 Principals

- **Account.** A registered user. Account authentication—by password, passkey
  (WebAuthn), one-time email code, OpenID Connect, or GitHub OAuth2—grants
  access to the service. It never grants the ability to decrypt protected
  content. As auxiliary session-layer defenses against credential replay and
  cookie exfiltration, native clients bind OAuth sessions with PAR (RFC 9126),
  PKCE S256 (RFC 7636), Issuer Identification (RFC 9207), and DPoP (RFC 9449,
  using `ML-DSA-87` per RFC 9964 in production—with `ES384` solely as an
  OpenSSL 3.0 dev/CI fallback—and never 256-bit curves), and supporting
  browsers progressively bind session cookies via W3C DBSC.
  Native clients are RFC 8252 public clients and do not claim FAPI 2.0
  conformance.
- **Account identity key.** A signing key generated on a client and controlled
  by the account. It authorizes the key that certifies the account's devices.
- **Device.** One client installation with its own signing and decryption keys,
  certified under its account's identity key. Automation clients, such as
  command-line tools and agents, are devices whose certificates restrict their
  permissions.
- **Workspace.** A set of folders and documents together with its members. A
  workspace's authorization history begins with a signed creation record.
- **Member.** An account admitted to a workspace by a member who holds the
  permission to do so.
- **Share link.** A grant to a document or folder whose secret is carried in the
  fragment of a URL. A share link defines a permission, an expiry, and a limit
  on the number of guests it may create.
- **Guest invitation.** A share link limited to a single guest and carrying a
  display name.
- **Guest.** A temporary principal without an account. A guest is created when a
  browser opens a share link or a guest invitation. Each guest holds its own
  keys and a certificate, issued under the share link's secret, that limits
  the guest to the link's resources, permission, and lifetime.
- **Publication.** An explicit action by an authorized member that makes a
  document readable by anyone as plaintext.
- **Plugin.** Third-party or official code that runs inside a client, isolated
  from the application, with only the capabilities a user grants it.

### 1.3 Protected Content

- Document bodies, titles, and tags.
- Folder names and the folder hierarchy, except that the server learns which
  resources each share link covers.
- Workspace names, role names, and workspace settings that the server does not
  need to read.
- Attachments and comments.
- Presence information, such as other editors' cursors and selections.
- Audit log activity entries, notification content that describes protected
  content, and synchronized account preferences (bookmarks, default open mode,
  keybindings, core plugins, Neovim settings, appearance, and language).
- Data derived from the above, including edit history, snapshots, search
  indexes, and previews.

### 1.4 Data Visible to the Server

- Identifiers of workspaces, folders, documents, accounts, devices, and guests.
- Device display names/descriptions in enrollment requests and device
  certificates, workspace retention settings (trash and history retention days),
  and email addresses in workspace invitations.
- Which principals can access which resources, with which permissions and
  expiry times.
- Which principal requests which resource, and when.
- Sizes and timing of encrypted objects and requests, and network addresses.
- Which resources are in the trash, and since when.
- Account authentication data, such as email addresses, optional federated
  handles (`@localpart:server`), home server / peer replication topology, and
  off-DAG federated invitation metadata.
- Published documents, custom slugs, site groupings (`publication_sites`),
  `/sitemap.xml`, RSS feeds, and rendered Open Graph cards, which are plaintext
  by design.
- Optional auxiliary routing metadata when enabled: Web Push subscription
  endpoints/P-256 keys (outside E2EE) and zero-knowledge Git relay target
  host/port/protocol/timing (ciphertext-only TCP/WebSocket tunnel).
- Detached attachment encrypted chunks remain on the server until their
  resource is purged or the workspace is deleted.

## 2. Adversaries

| ID | Adversary | Capabilities |
| --- | --- | --- |
| A1 | Network attacker | Observes, records, modifies, and injects network traffic. |
| A2 | Storage compromise | Obtains a copy of the database, object storage, or backups. |
| A3 | Curious operator | Reads everything the server stores and receives while following the protocol. |
| A4 | Malicious server (or compromised peer server) | Deviates from the protocol: alters, injects, replays, withholds, reorders, or deletes data, and presents different views to different clients or peers. |
| A5 | Removed principal | A former member, a revoked device, or a guest whose link has been revoked. |
| A6 | Malicious authorized principal | A member, device, or guest acting against other principals within its own permissions. |
| A7 | Compromised endpoint | Malware or an attacker with control of an unlocked client device. |
| A8 | Future decryption adversary | Records ciphertext today to decrypt it later with a quantum computer or improved cryptanalysis. |
| A9 | Link holder | Anyone who obtains a share link or guest invitation. |

## 3. Security Claims

Each claim states whether the protection is **prevented** by cryptography,
**detected** by clients, or **enforced** by the client software.

### C1. Content confidentiality — prevented

Adversaries A1 through A4 cannot obtain protected content or the keys that
decrypt it. Clients encrypt keys only to principals and devices whose
admission and certification they have verified under C3. This claim does not
extend to web clients running code supplied by a malicious server (N6).

### C2. Content and authorization integrity — prevented

Every change to protected content, and every change to membership,
permissions, devices, guests, and share links, is signed by a device or guest
of a principal authorized to make that change. Clients reject changes that are
unsigned, carry an invalid signature, or exceed the signer's permissions.
Adversaries A1 through A4 cannot forge or alter such changes. A malicious
server can still withhold, delay, or reorder them (N1). Presence information is
encrypted but not signed (N14).

### C3. Membership and device integrity — prevented, with first-use trust

The server cannot add a member, guest, or device, or extend a permission,
without a signature chain that clients verify back to the workspace's creation
record and to the account identity keys involved. Clients trust each other
account's identity key on first use, so members are added without the inviter
and the invitee comparing anything, and users can confirm an identity at any
time by comparing a verification code over a separate channel and marking the
account as verified. An account never changes its identity key; an address
that comes to belong to another account, as after an account reset, is shown
as an identity change, and the new account is unverified. Until a user
confirms an identity, a malicious server can substitute that account's
identity key at first contact (N8).

A device joins an account only when a user approves it on a full device of
the account after comparing seven emoji that both devices show (key hierarchy,
section 2.5). Someone who holds the user's sign-in, or the server, can make a
request to join appear on every full device of the account, with emoji of its
own; it cannot make the emoji of its request match those of another device's,
except with a chance of 2<sup>-42</sup> per request, and the server limits the
requests an account receives (N19).

### C4. Fork, eclipse, and rollback detection — detected

Each client keeps the authorization states and account log states it has
verified and never moves back to an older one, and every signed structure
names the states its signer had verified.

- **Account logs and legacy v1 workspaces** are strictly linear: at most one
  account record or v1 authorization entry can be accepted at each sequence
  number, so serving a conflicting record/entry at an accepted sequence number
  or a non-extending successor triggers an immediate fork warning.
- **V2 federated DAG workspaces (`dag_v2`)** allow concurrent authorization
  entries across independent servers and converge deterministically via state
  resolution ([Authorization](authorization.md), section 8.1); clients instead
  detect and warn on stale-branch/eclipse conditions (`federation_warnings`),
  quarantine poisoned key-chain branches via directed taint propagation, and
  still detect forks on any account log.

While a fork warning is active and undismissed, the client delivers no keys in
the affected workspace, adds no members to it, and holds queued changes and
requests; a fork of the user's own account halts every delivery and outbound
submission. Dismissing the warning means trusting the history the server
currently shows. The protocol does not prevent divergence, does not detect a
server that only withholds newer objects, and does not guarantee freshness to a
client that has never verified any state of the workspace (N12).

### C5. Secrecy after removal — prevented

Removing a member, revoking a device, or revoking a share link moves every
affected resource to new keys that are not made available to the removed
principal. The expiry of a share link takes effect when a member records the
link's revocation, and a guest is removed by revoking its link. A removed principal
cannot decrypt content written after this transition by clients that have
verified it. A malicious server that withholds the transition from a client
cannot make it accept changes made after the transition: those changes name the
transition's state and wait until the client has verified it (C4). Until the
transition completes, the server stops serving a
removed member or guest, but that restriction is not a cryptographic guarantee;
it does not apply to a revoked device whose user is still signed in (N18).
Content and keys obtained before removal remain exposed (N5).

### C6. Share links — prevented, for holders of the link

The share link secret is placed in the URL fragment (optionally wrapped
client-side with a password via PBKDF2-HMAC-SHA256 and AES-256-GCM) and is
never sent to the server by conforming clients. The server cannot read the
linked content. Anyone who holds the link (and its password, if protected) is
authorized by design (N9) and can become a guest. The number of guests is
limited by the server (N16). Revoking a link follows C5.

### C7. Long-term confidentiality and authenticity — prevented

All public-key cryptography that protects the confidentiality or authenticity
of protected content, keys, membership, devices, and guests uses post-quantum
algorithms standardized by NIST. A post-quantum algorithm may be combined with a
classical algorithm, but no claim in this document depends solely on
elliptic-curve or RSA cryptography. Data recorded by adversary A8 does not
become decryptable through progress against elliptic-curve or RSA problems.
Transport connections use TLS 1.3 with hybrid post-quantum key exchange as an
additional layer. No claim depends on transport security.

### C8. Algorithm agility

Every encrypted or signed object identifies the algorithm suite that produced
it. New suites can be introduced, and existing suites retired, without
reinterpreting data produced under another suite.

### C9. Recovery

An account's secrets can be restored on a new device only through an existing
device that the user confirms, or through a recovery key generated and shown
on a client. The server and the operator cannot restore them. If an account
loses all of its devices and its recovery key, content that only that account
could decrypt is permanently unrecoverable. Guests have no recovery. A guest
whose browser data is lost ceases to exist, and the browser may create a new
guest only if the share link is still valid.

### C10. Plugin confinement — enforced

A plugin runs isolated from the application, from other plugins, and from the
device's keys. It can read or change protected content, and can contact a
network origin, only through capabilities that a user has granted to it. A
plugin never receives private keys or symmetric keys. Personal plugins are
restricted in both workspace scope and request context to workspaces where the
account holds `Permission::PersonalPlugins`. Passive lifecycle events
(`document.opened`, `document.saved`, `document.created`) and passive ambient
chrome hooks (`tree.decorate`, document headers, and status bar items) allow
plugin data on the named documents without granting implicit plaintext reads
when `documents:read` has not been granted. Protected content leaves end-to-end
encryption through a plugin only when a user has granted that plugin both
access to the content and access to a network origin (N13).

### C11. Content does not act on the device — enforced

Documents, comments, and plugin views are written by other people and
plugins, so the clients treat what they contain as untrusted:

- A link to a RefMD document opens it in the application. An `http`, `https`,
  or `mailto` link opens only after the user confirms it in a dialog that
  shows the whole address; addresses with user information, control
  characters, or invisible formatting characters are refused. Every other
  link, such as `javascript:` or `file:`, is refused. Preinstalled and
  third-party plugins follow the exact same rules with zero special privilege:
  in non-document views (`dialog`, `header`, `status`) and on non-Markdown
  `href` elements, external links open only origins the plugin was granted and
  `[[wikilink]]` resolution requires `documents:read`; inside `refmd-markdown`
  rendered in a document-bound view (`document`, `preview`, `pane`, or
  `fullscreen` bound to a document), external links follow the standard
  full-URL confirmation dialog, `[[wikilink]]` clicks navigate strictly inside
  the host without returning workspace data to the plugin, inline attachment
  rendering/opening is strictly scoped to the view's bound document, and
  opt-in host pickers (`data-action="attach"`, `data-action="wikilink"`,
  `data-suggest="wikilinks"`) run inside the host and deliver only the single
  user-chosen item.
- Images are drawn only from data carried in the content or in attachments,
  never fetched from other servers, which would learn who reads the document
  and when. SVG images are sanitized as for plugins (plugins, section 5.8)
  and drawn at most 4096 pixels wide and high. Raster images are decoded only
  when their header shows at most 16,384 pixels in each direction and 50
  million pixels in all frames.

### C12. Decentralized server-to-server authentication and consent — enforced

When decentralized synchronization is enabled across independent servers:

- **Cryptographic server authentication & peer controls.** Every
  server-to-server request is signed with the origin server's ML-DSA-87 key
  (`/_refmd/key/v1/server`, TOFU-pinned with signed `KeyRotationAttestation`),
  verified against canonical request bindings and a bounded replay nonce cache.
  Peer discovery allows at most single-hop `.well-known/refmd/server`
  delegation, operators enforce static allowlist/denylist plus the dynamic
  database-backed federation blocklist (`Refmd.Federation.Blocklist`), pending
  invites are capped (200/user, 10/origin), and peers validate DAG entries with
  the shared Rust core without ever receiving workspace keys or plaintext
  (C1, C2).
- **SSRF protection.** Outbound federation, Web Push subscription validation,
  and the zero-knowledge Git relay (using single-use tokens, strict origin
  checks, and allowed ports/hosts) resolve DNS and refuse loopback, link-local,
  RFC 1918 / RFC 6598 / ULA, and other non-public IP ranges unless explicitly
  exempted (`REFMD_FEDERATION_ALLOWED_CIDRS` for federation).
- **Opt-in handles and enumeration controls.** Accounts have no external handle
  by default and cannot be queried from other servers until the user explicitly
  registers one. Live handle availability checks
  (`GET /api/account/handle/available`) require an authenticated session and
  are rate-limited per client address.
- **Two-stage consent.** A remote server cannot silently add a user to a
  workspace: external invitations remain pending until the invitee's full
  device explicitly signs an acceptance, and declining stays strictly local
  with no outbound signal to the inviting server.

## 4. Not Protected

- **N1. Availability.** A malicious server can delete, withhold, delay, or
  reorder data and can deny service.
- **N2. Metadata.** The data listed in section 1.4 and inferences drawn from
  traffic analysis.
- **N3. Compromised endpoints.** Malware, screen capture, clipboard access,
  input methods, and accessibility tools on a device that holds keys.
- **N4. Authorized principals.** A principal can read, copy, export, and share
  everything it is permitted to access.
- **N5. Previously obtained data.** Content and keys obtained before a removal.
  Existing ciphertext is not re-encrypted when keys change.
- **N6. Web application code.** Browser clients execute code served by the
  server. A malicious server or a compromised web origin can serve code that
  extracts keys or plaintext. Native clients installed from signed releases do
  not depend on code served at run time.
- **N7. Forward secrecy of stored content.** A compromised device exposes all
  content that the device can decrypt, including history. Recovery from a
  compromise consists of revoking the device under C5.
- **N8. Unconfirmed identities.** Substitution of an account's identity key at
  first contact, for accounts whose identity a user has not confirmed. The
  server decides which account an invited address belongs to, so it can have a
  member's device add an account of its choosing under an invited address; it
  cannot invite addresses, choose roles, or add accounts without a member's
  signed invitation or entry.
- **N9. Leaked share links.** Anyone who obtains a share link before it is
  revoked.
- **N10. Published and exported content.** Publication makes a document
  plaintext on the server by design. Export writes plaintext files outside the
  application.
- **N11. Recovery key compromise.** Possession of an account's recovery key is
  equivalent to control of the account's secrets.
- **N12. First-contact freshness.** A client that has never verified any state
  of a workspace can be shown an older authorization state.
- **N13. Granted plugins.** A plugin can misuse the capabilities a user grants
  to it. A plugin granted both access to content and access to a network
  origin, such as a Git synchronization plugin, can send that content to the
  origin.
- **N14. Presence authenticity.** A principal who can read a document can
  forge cursor and selection information that appears to come from another
  principal of the same document.
- **N15. Audit completeness.** Audit entries are written by the client that
  performs an operation, and a principal can omit them.
- **N16. Guest limits.** The number of guests that join through a share link is
  limited only by the server.
- **N17. Workspace structure toward guests.** Guests receive the identifiers and
  public keys of a workspace's members and the permissions of its roles, which
  they need to verify the changes they see.
- **N18. Revoked devices and the server.** The server authenticates users, not
  devices. A revoked device whose user sessions and tokens remain valid keeps
  receiving the ciphertext of its user's workspaces until the user signs out
  everywhere, which ends every session and token issued before it. It cannot decrypt content written
  after the key transition (C5), and it cannot move resources to the trash,
  purge, or publish them, which the server allows only under requests signed by
  a device valid in the latest account log.
- **N19. Approval without comparison.** A user who approves a request to join
  the account without comparing its emoji with a device in their hands adds
  whatever device made it. Someone who holds the user's sign-in can make such
  requests appear on the user's devices whenever it wants, up to the server's
  limit of five in ten minutes and twenty a day; each shows the device's own
  description, which nothing verifies. Approval needs the prompt itself, which
  shows the emoji, and denying offers to sign out every device.
- **N20. Plugin interfaces.** A plugin's views are drawn in the client's
  window, and a plugin can make them look like the client's own interface,
  including its prompts. To mitigate spoofing, third-party plugin dialogs,
  choice dialogs, and full-screen overlays always display a host-owned,
  non-overrideable attribution bar identifying the plugin (with control and
  bidirectional formatting characters stripped, clipped content containers so
  negative margins cannot cover host chrome, and non-interceptable `Escape`
  exit in full-screen mode), and floating popovers are size-clamped and
  stripped of arbitrary positioning. Installing a
  plugin remains the user's decision to trust its publisher.
- **N21. Session-layer binding & auxiliary transports.** DPoP sender
  constraints (RFC 9449) and browser DBSC reduce the utility of exfiltrated
  bearer tokens or session cookies moved to another host, and are auxiliary
  controls over service access. They do not protect against an attacker who
  executes code directly on the signed-in device (N3), nor do they alter the
  end-to-end encryption boundary: browsers without DBSC continue using
  standard session cookies, and DBSC browser keys (`ES384`/`ES256`/`RS256`) and
  Web Push subscription keys (P-256) are outside the post-quantum E2EE claims
  (C7). Likewise, exposing `refmd mcp --http` / `refmd share mcp --http`
  locally or behind `--public-url` transfers decrypted plaintext from the
  operator's device to the authenticated MCP client (N4, N10); use a
  restricted device and keep Bearer/OAuth approval tokens secret.

## 5. Assumptions

- Clients obtain randomness from the operating system's cryptographically
  secure random number generator, or from the browser's equivalent.
- Device keys at rest are protected to the extent provided by the platform's
  key storage, such as the system keychain, credential store, or a browser's
  non-extractable keys.
- Users confirm identities over a separate channel when they need protection
  against first-contact substitution.
- The cryptographic algorithms in use meet their standardized security goals.

## 6. Out of Scope

This document does not address:

- Key transparency logs or external witnesses.
- The update mechanism for native clients.
- Forward secrecy or post-compromise security for live collaboration traffic.
- Account authentication mechanisms, which are specified separately.

## 7. Rationale

**No forward secrecy claim for stored content.** Collaborative documents keep
their history readable by every current member. A device that can read a
document can therefore read the stored snapshots and history of that document,
and per-message forward secrecy would protect only edits that never reach
storage. Revoking a compromised device and moving to new keys (C5) is the
recovery that matters for this kind of data.

**Detection rather than prevention of forks.** Preventing a server from
presenting different views requires parties outside the server's control, such
as independent witnesses or transparency logs. Many deployments, including
self-hosted ones, have no such parties. Binding authorization state into signed
changes lets clients detect divergence whenever they interact.

**Post-quantum public-key cryptography only.** Content stored by the service
must remain confidential for years, and signatures on membership and devices
form the root of trust for every key delivery. Public guidance issued in
December 2026 calls for an immediate transition from elliptic-curve and RSA
cryptography to the NIST post-quantum standards
([NSA](https://www.nsa.gov/Press-Room/Press-Releases-Statements/Press-Release-View/Article/4662430/nsa-advises-immediate-transition-to-post-quantum-cryptography-to-protect-nation/),
[NCSC](https://www.ncsc.gov.uk/news/ncsc-advises-urgent-action-on-migration-to-post-quantum-cryptography)).
Current analysis of the module-lattice standards finds no practical attack and
recommends the highest security level each application can support
([CIRG](https://cirg.org/statements/1/)).
