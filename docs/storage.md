# Local Storage

This document specifies how a client stores data on its device: the encrypted
database, its key, what it contains, and how it stays consistent with the
server. The data it holds is received and sent as specified in
[Synchronization and Server API](sync.md).

## 1. Database

Each device has one SQLite database per server and account, and a guest has one
per share link. The database is encrypted as a whole with SQLCipher 4,
including its indexes and journal, under a 256-bit key used directly as the
raw database key.

| Target | Location | SQLite build |
| --- | --- | --- |
| Desktop | The platform's application data directory | SQLCipher, bundled with the client |
| Command line | The user's data directory | SQLCipher, bundled with the client |
| Web | The origin private file system, through a pool of synchronous access handles | SQLCipher compiled to WebAssembly, with LibTomCrypt |

The command-line client is a device of its own, with its own database. Two
devices never share a database.

A database records its version, which covers its tables and the encodings of
what it holds, such as objects, records, and secrets. A newer client brings a
database of an earlier version to its own with a migration. A database of a
version the client does not know, or whose stored data does not decode, is not
opened: the client says that the device's data was written by an incompatible
version of RefMD, and after a protected confirmation removes the database and
its key from the device, which then signs in and is added to its account again
([Key Hierarchy](crypto/key-hierarchy.md), section 2.5). During operation, an object of a type the client
does not know, as from a newer server, is skipped and counted; the scope's
cursor moves past it.

## 2. Database Key

The database key is generated from the system random number generator when the
database is created.

- **Native targets.** The key is stored in the platform credential store: the
  Keychain on macOS, the Credential Manager on Windows, and the Secret Service
  on Linux. On Unix systems without a credential store, the desktop and
  command-line clients fall back to storing the key in a file readable only by
  the user (and the CLI states this when it is set up; Windows has no file
  fallback). The key directory must be a directory of the user, not a link, with
  mode 0700, and key files are neither read nor written through links. When a
  credential store exists but fails, for example because it is locked, the
  client reports the failure instead of using a file.
- **Web.** A non-extractable AES-256-GCM key, generated with WebCrypto and
  stored in IndexedDB, wraps the database key, and the wrapped key is stored
  next to it. The client unwraps the database key when it starts.

Device private keys and every other secret are stored only inside the
database, so the database key protects them all.

## 3. Web Client

The core and the database run in one dedicated worker. The user interface
communicates with it by messages.

Synchronous access handles are exclusive, so one dedicated worker per origin
holds the database at a time. Tabs elect a single leader worker via an
exclusive Web Lock (`refmd-store`). The leader opens the database and runs
synchronization, while all tabs route requests to the leader over per-tab
`BroadcastChannel` channels (`refmd-store-tab:<id>`) and receive live updates
and sign-out events over the shared bus (`refmd-store-bus`). Each tab holds a
liveness Web Lock (`refmd-tab-close:<id>`) so the leader cleans up resources
and presence when a tab closes; when the leader tab closes, the browser
releases the leader lock and another open tab's worker automatically takes over
as the new leader. (If exclusive leader handoff is unavailable, a secondary tab
displays an `OpenElsewhere` prompt rather than corrupting storage.) Browser
`localStorage` `storage` events additionally mirror device-local UI state
(language, scratch notes, plugins, appearance) across tabs, and the PWA service
worker (`priv/static/sw.js`) caches static client assets and deep-link shells
for offline startup.

The client requests persistent storage when it first stores data, because a
browser may otherwise evict the origin's data, including device keys and unsent
changes. If the request is denied, the client tells the user what may be lost.

## 4. Contents

| Group | Contents |
| --- | --- |
| Secrets | Device signing and encryption key seeds; the account secrets with their generations; v2 content-addressed `workspace_keys_v2` and `resource_keys_v2` (keyed by `key_id`, with `poisoned` quarantine flags) and legacy v1 keys by epoch/version; secrets of share links the user created; audit key seeds; for a guest, its keys and the link secret; for a native client, its OAuth refresh token, stored as soon as the server issues it ([Synchronization](sync.md), section 2.1) |
| Counters | The sender counter of each base key and label ([Wire Format](crypto/wire-format.md), section 3.2); the next header sequence number of each resource |
| Logs | The verified records of every account log and authorization log, in their raw encodings (evaluated states are rebuilt in memory at startup; section 5) |
| Objects | Every object received, in its encoding, with its scope, position, type, resource, acceptance result and the reason for it, and whether its content waits for a key or could not be read; plus pending `requests`, `federation_warnings`, `opened_notifications`, and audit metadata (`audit_titles`, `audit_renames`, `audit_deliveries`) |
| Cursors | The last stored position of each account and workspace scope |
| Documents | The collaborative state of each document, as a snapshot of the state with the changes appended since; its decrypted title, type, parent, `document_tags`, and trash state apart from the state; `document_links` (and legacy `links`) |
| Search | A full-text index of titles, bodies, and tags, with the trigram tokenizer, and the documents changed since they were indexed |
| Outbox | Submissions and `attachment_uploads` awaiting the server's reply, in their exact bytes |
| Attachments | Encrypted chunks, decrypted when displayed |
| Device settings | Installed plugins and their grants, window layout, text size/zoom, attachment cache size limit, member addresses, verified members and identity keys, and encrypted copies of synchronized account preferences (`bookmarks`, `open_mode`, `keymap`, `features`, `core_plugins`, `nvim_*`, `appearance` including per-theme settings, `theme_package` ≤ 2 MiB, `git_credentials`, `language`) with per-key LWW timestamps |

Decrypted document text exists only inside the encrypted database and in
memory.

Choices that apply before sign-in are also cached outside the database: the
interface language and the appearance, with the installed themes' records and
settings, isolated per account under the application data directory on desktop
and in the browser's local storage on the web, and the theme packages, by hash,
beside them or in a per-account browser cache storage ([Themes](themes.md),
section 9). When signed out, the client resets to the default theme so no
account's appearance leaks to the sign-in screen or to another account. Once
signed in on a full device, `appearance` (`mode`, `theme`, `enforce_contrast`,
`show_ribbon`, and per-theme `theme_settings`), `theme_package` (up to 2 MiB),
and `language` synchronize end-to-end encrypted across the account's full
devices via `AccountPreferences` ([Wire Format](crypto/wire-format.md), section
5.5). Only oversized local theme packages (> 2 MiB, up to 20 MiB) remain
device-local. None of them is content of a workspace.

## 5. Consistency

- **Receiving.** The objects of one `ObjectBatch`, the documents they change,
  and the cursor that follows them are written in one transaction; a document
  that several changes of the batch touch is stored once. An object whose
  content cannot be decrypted or imported is recorded as unreadable, and the
  rest of the batch is taken in. If the database fails, nothing of the batch
  is kept, and the client joins the scope again from its cursor.
- **Evaluating.** An object that refers to an account log state or an
  authorization state that the client does not hold yet waits, and is
  evaluated again when an account log or the workspace's authorization state
  grows. An object refused for any other reason is never evaluated again. A
  change whose resource key the client does not hold yet waits for the key,
  and only such changes are read again when a key arrives. When the set of
  accepted changes of a document changes, for example because changes are
  discarded, the client rebuilds the document from its base snapshot and its
  accepted changes. Otherwise it applies new changes incrementally.
- **Storing documents.** Each change of a document appends the operations it
  added to the stored state; after 128 appended changes or 256 KiB, the state
  is written again as one snapshot. Changing a document marks it for the
  search index. Once the client has been idle for a second, it indexes marked
  documents 16 at a time, or 64 while more than 256 wait, as after an import
  or a first catch-up, yielding between batches. A search indexes at most 32
  marked documents itself and answers from the index; while documents wait,
  the search view says how many, since results may be incomplete.
- **Starting.** The client rebuilds the logs and workspace states from the
  records and objects it accepted. It verified each signature before storing
  the structure, and the database authenticates every page, so signatures are
  not verified again; every other rule is.
- **Signing.** Allocating a header sequence number, reserving the exact sender
  counter values needed for the batch or chunks in `sender_counters`, signing,
  and adding the submission to the outbox happen atomically in one SQLite
  transaction before anything is sent, so a crash never reuses a sequence
  number or counter value.
- **Sending.** A submission leaves the outbox only when the server replies. A
  rejected submission is evaluated again, as in [Synchronization](sync.md),
  section 6.
- **Conflicts.** A submission of authorization log entries is queued with its
  intent: the change the user asked for, such as adding an account with a
  role. After a `conflict`, the client keeps it queued until it has caught up
  past the entry that took its place. If the log already holds the queued
  entry, the reply was lost and the submission is removed. Otherwise the client
  builds the change again on the new last entry, with new key deliveries and,
  for removals, new keys. It checks the change against the new state before
  replacing the queued submission in place, and drops and reports a change
  that the new state no longer permits. `pending` and `quota` rejections stay
  queued and are sent again. Any other rejection drops the submission and is
  reported.

## 6. Eviction

Attachment chunks are a cache. When it holds more than its size limit after a
download, the chunks of the attachments opened least recently are deleted,
whole attachments at a time, until it fits again; they are downloaded again
when they are next opened. The limit is 1 GiB on the desktop and in the
command-line client, and in a browser the smaller of 500 MiB and a fifth of
the storage the browser grants the client's origin; the device setting
`attachment-cache-limit`, in bytes, overrides it. Never evicted are chunks not
yet uploaded, attachments that wait for their upload, and the attachment that
was just opened. Detaching an attachment (`delete_attachment`) immediately
deletes its local chunks when unreferenced by any active or trashed document,
and manual cache GC (`gc_attachment_cache`) reclaims any unreferenced uploaded
chunks from the local store. Everything else is kept until deleted on purpose.

## 7. Deletion

- Logging out on a device, signing out everywhere, or revoking it from one of
  the account's other devices, deletes its database, its key, its per-account
  appearance settings and theme packages, and any decrypted attachment copies
  opened in external applications, and resets in-memory appearance and session
  handlers to their defaults. Switching accounts instead keeps the account's
  encrypted database, key, and per-account appearance isolated on the device so
  the user can return without re-enrolling while clearing in-memory state and
  temporary opened attachments.
- When the account leaves or is removed from a workspace, or a restricted
  device's scope no longer includes it, the client deletes that workspace's
  data in one transaction: its documents, their states and search entries,
  its objects, keys, link secrets, audit keys, attachments, notifications,
  and queued changes. It decides from the authorization log it verified,
  once the workspace's scope has caught up, never from what the server
  lists. A device that was offline when its account was removed learns it
  when it next joins the workspace: the server refuses the join with the
  entries up to the removal, which the device verifies
  ([Synchronization](sync.md), section 4.1).
  It keeps its sender counters and header sequence numbers, which
  must not repeat if the account is added again, and the workspace's name,
  to tell the user once. A device added again catches up from the start.
  Content obtained before the removal is not protected by this deletion
  ([Threat Model](security/threat-model.md), N5).

## 8. Rationale

**One encrypted database.** Keys, logs, documents, and search indexes must be
updated together, and SQLite transactions provide that atomicity. Encrypting
the whole file, rather than chosen columns, also protects the search index and
the journal, which contain document text.

**Single leader worker across tabs.** The web storage that supports
synchronous, transactional access (`SyncAccessHandle`) gives one dedicated
worker exclusive access to the OPFS pool. Electing a single leader worker with
Web Locks and proxying other tabs' requests over `BroadcastChannel` lets
multiple tabs edit and stay in sync simultaneously while keeping one database
owner and one WebSocket connection, with automatic failover when the leader tab
closes.
