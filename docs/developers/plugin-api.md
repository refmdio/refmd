# Plugins

This document specifies how plugins extend RefMD clients: the module format,
the interface between a plugin and the client, the capabilities a user grants,
the views plugins show, what plugins can contribute, and how they are
installed. The requirements are F-EXT-1 to F-EXT-8 in
[Requirements](../architecture/requirements.md). The confinement claims are C10 and C11 in the
[threat model](../architecture/security/threat-model.md), and what a plugin can still do is in
N13 and N20.

## 1. Module

A plugin is one WebAssembly module, which runs unchanged on every platform:

- It is a core module that uses the WebAssembly 2.0 instruction set, built for
  `wasm32-unknown-unknown` or `wasm32-wasip1`. It imports `refmd::call` (section
  2) and optionally RefMD's **Micro-WASI** (`wasi_snapshot_preview1`) safe
  subset:
  - Allowed: `random_get` (OS / Web Crypto CSPRNG), `clock_time_get` /
    `clock_res_get` (`REALTIME` and `MONOTONIC`, quantized to 1 ms),
    `fd_write` / `fd_fdstat_get` on stdout/stderr (`fd 1`/`2`, captured into an
    in-memory diagnostic log ring buffer shown in Plugin settings),
    `sched_yield`, clock-only bounded `poll_oneoff`, empty `args_*` /
    `environ_*` (zero host env leakage), and `proc_exit` (cleanly trapped).
  - Denied: all host filesystem (`path_*`, `fd_prestat_*`, `fd_read`, etc.) and
    network socket (`sock_*`) calls always return `EACCES` / `EBADF` / `ENOSYS`.
    Documents, attachments, secrets, and network traffic remain exclusively
    behind `refmd::call` capability checks.
  - Reactor modules exporting `_initialize()` (such as Go `GOOS=wasip1
    -buildmode=c-shared` with `//go:wasmexport`, TinyGo, Zig, C/C++ `wasi-sdk`
    / `zig cc`, or Rust `wasm32-wasip1`) are initialized once immediately after
    instantiation.
- Language-agnostic packing & JSON Schema: authors in any language can use
  `refmd plugin init --lang rust|go|ts|as|zig|c|moonbit`, `refmd plugin pack`,
  `refmd plugin inspect`, and `refmd plugin schema` against the manifest JSON
  Schema (source: `priv/static/schemas/plugin-manifest-v1.json`). Language-specific SDK setup,
  starter scaffolding (`refmd plugin init`), and build recipes live in `sdk/README.md`.
- It carries these custom sections:

  | Section | Content |
  | --- | --- |
  | `refmd-plugin` | The manifest (section 4), a UTF-8 JSON document |
  | `refmd-templates` | The templates of the plugin's views (section 5.2), a UTF-8 JSON object of template names and template sources; optional |
  | `refmd-style` | The plugin's stylesheet (section 5.6), UTF-8; optional |
  | `refmd-locales` | The plugin's message catalogs (section 4.1), a UTF-8 JSON object mapping language tags to `key -> text` objects (merged with `manifest.messages`); optional |
  | `refmd-script` | Embedded UTF-8 script source (at most 4 MiB) for script-engine runtimes such as `refmd-js-runtime.wasm`, readable by the plugin itself via `runtime.script`; optional |

- The module is at most 32 MiB, and its templates and stylesheet at most
  4 MiB together.

The client identifies an installed module by its SHA-384 hash. A plugin can be
written in any language that produces such a module; section 9.3 describes
the kit for Rust.

## 2. Interface

### 2.1 Exports and imports

```
(export "memory" (memory 1))
(export "refmd_alloc"   (func (param i32) (result i32)))        ;; size -> pointer
(export "refmd_dealloc" (func (param i32 i32)))                 ;; pointer, size
(export "refmd_handle"  (func (param i32 i32) (result i64)))    ;; request -> response

(import "refmd" "call"  (func (param i32 i32) (result i64)))    ;; request -> response
```

A request or response is a byte string in the plugin's memory. A function that
returns one returns `(pointer << 32) | length`. The side that allocated a
response with `refmd_alloc` is the plugin; the side that reads it calls
`refmd_dealloc` when it is done:

- The client calls `refmd_handle` with a request it has written into memory
  allocated by `refmd_alloc`; the plugin frees that request buffer with
  `refmd_dealloc` once read, and the client reads the response and frees the
  response buffer with `refmd_dealloc`.
- The plugin calls `call` with a request in its own memory. The client writes
  the response into memory it allocates with `refmd_alloc`, and the plugin
  frees it.

### 2.2 Messages

Requests and responses are UTF-8 JSON objects:

```
{ "method": "command.run", "params": { ... } }
{ "result": ... }
{ "error": { "code": "denied", "message": "..." } }
```

Calls are synchronous: a plugin instance handles one request at a time, and a
host function returns before the plugin continues. Error codes are `denied` (a
capability is missing), `invalid` (a malformed request), `not_found`, `limit`,
and `failed`.

Workspaces, documents, folders, and attachments are named by opaque strings
that the client assigns and keeps stable.

### 2.3 Client requests

The client sends these requests to `refmd_handle`. A plugin answers the ones
its manifest declares and `plugin.activate`, and replies `not_found` to others.
A view answer is defined in section 5.1, and a choice in section 6.2.

| Method | Parameters | Result |
| --- | --- | --- |
| `plugin.activate` | `capabilities`, the granted capabilities; `settings`, the plugin's settings on the device (section 6.16); `language`, the interface language tag | `null` |
| `command.run` | `command`; `workspace`, the workspace shown; `document` and `selection` (`{"start", "end"}` in UTF-8 bytes), the active ones, or the item the command was chosen for in a menu: `document`, `folder`, `tag`, `link`, or `attachment` (section 6.1) | `null`, a view answer to show in a dialog, or a choice |
| `choice.query` | `choice`, `query`, the text typed | `{"items"}` |
| `choice.chosen` | `choice`; `item`, the chosen item's identifier, or `text`, the text typed | `null`, a view answer, or another choice |
| `render` | `instance`; `language`, `source`; `document`, the document the block is in; `theme` (section 5.12); `width` in pixels | `{"svg"}`, or a view answer |
| `inline.render` | `document`; `matches`, an array of `{"pattern", "text", "start", "end"}` | `{"results"}` (section 6.4) |
| `editor.decorate` | `document`, `text` | `{"decorations"}` (section 6.5) |
| `editor.key` | `document`, `key`, `context`, `block` (`{"start", "text"}`), `selection` | `{"handled"}`, with `edits` and `selection` when handled |
| `editor.paste` | `document`, `selection`, `items`; `drop`, a boolean | `{"handled"}`, with `insert` and `attachments` when handled |
| `decoration.activate` | `document`, `decoration`, the identifier of a decoration | `null`, a view answer to show beside it, or a choice |
| `completion.query` | `document`, `completion`, `trigger`, `query`, `position` | `{"items"}` (section 6.6) |
| `view.open` | `instance`; `view`; `place` (section 5.1); `document`, `workspace`, `attachment`, `text`, and `selection` where the place has them; `theme`; `language` | A view answer |
| `view.event` | `instance`, `view`, and `event` (section 5.4); `document`, for a view of a document or a part of one | `null`, or a view answer |
| `view.text` | `instance`, `document`; `text`, when it changed; `selection` | `null`, or a view answer |
| `view.theme` | `instance`, `theme` | `null`, or a view answer |
| `view.presence` | `instance`, `view`, `document` (or `null`), and `peers`, an array of `{"peer", "name", "state"}` for collaborators currently viewing the same `(document, plugin, view)` | `null`, or a view answer |
| `view.close` | `instance` (also auto-cancels active `view.timer` entries and `network.stream` sessions bound to `instance`, and broadcasts `view.presence` departure) | `null` |
| `network.chunk` | `stream`, `instance` (when bound to a view); `status` and `headers` on the first chunk; `format` (`"sse"`, `"lines"`, or `"bytes"`); and `events` (`[{"event", "data", "id"}]`), `lines` (`[string]`), or `data` (base64) | `null`, or `{"updates"}` when bound to a view `instance` |
| `network.end` | `stream`, `instance` (when bound to a view); `status` and `headers` if no chunk preceded completion; `done` (boolean), `reason` (`"eof"`, `"cancelled"`, `"timeout"`, `"limit"`, or `"failed"`), and `error` (`null` on `"eof"`, otherwise equal to `reason`) | `null`, or `{"updates"}` when bound to a view `instance` |
| `tree.decorate` | `workspace`, `items`, the documents and folders shown | `{"items"}` (section 6.15) |
| `process.convert` | `processor`, `document`, `text` | `{"text"}` |
| `process.import` | `processor`, `name`, `content` (base64) | `{"documents"}` (section 6.7) |
| `process.export` | `processor`, `document`, `title`, `text`, plus optional `options`, `theme`, `fonts`, and `media` | `{"name", "content"}` (base64) |
| `task.run` | `task` | `null` |
| `event` | `event` (section 6.17), `workspace`; `document`, for an event about one; `changes`, for `documents.changed` | `null` |

### 2.4 Host functions

A plugin calls these through `call`. The client checks each against the
plugin's capabilities (section 3) before performing it. A client that does not
provide a function answers `not_found`. "Given" means given in the request the
plugin is answering (section 3).

| Method | Parameters | Result | Capability |
| --- | --- | --- | --- |
| `documents.list` | `workspace`, optional | `[{"workspace", "document", "parent", "path", "title", "type"}]`, where `parent` is the identifier of the document's folder, or `null` at the top of the workspace, and `path` is the folder titles and title joined by `/` | `documents:read`; without it, the documents of the plugin's own types in the workspace given |
| `documents.query` | `workspace`, optional; `fields`, any of `tags`, `links`, `embeds`, `block_ids`, `headings`, `front_matter`, `tasks`, `created`, `modified`, and `length`; `filter`, optional: `tag`, `folder`, `type`, and `front_matter`, an object of keys and values | The documents of `documents.list`, each with the fields asked for (section 2.6) | As for `documents.list` |
| `search` | `query`; `workspace`, optional; `limit`, at most 1,000 | `[{"workspace", "document", "title", "path", "excerpt"}]`, best first, as the client's search finds them | `documents:read` |
| `links.outgoing` | `document` | `[{"document", "title", "path", "text"}]`, resolving both `refmd://items/...` links and `[[Title]]` wikilinks in the workspace (`document`, `title`, and `path` are `null` when unresolved) | `documents:read` |
| `links.backlinks` | `document` | `[{"workspace", "document", "parent", "path", "title", "type"}]`, non-trashed documents in the workspace linking to `document` via `refmd://items/...` or `[[Title]]` | `documents:read` |
| `history.list` | `document`; `limit`, optional (`1..=500`, default `100`) | `[{"version", "at", "mine", "author"}]`, newest first (`author` is the voluntarily published profile display name or `null`, never an email address) | `documents:read` |
| `history.get` | `document`, `version` | `{"document", "version", "at", "mine", "author", "text"}`, reconstructing the document text at `version` | `documents:read` |
| `comments.list` | `document` | `[{"thread", "resolved", "range", "comments"}]`, where `range` is `{"start", "end"}` in UTF-8 byte offsets or `null`, and `comments` is `[{"comment", "author", "mine", "text", "created", "edited", "deleted"}]` | `documents:read` |
| `comments.create` | `document`, `text` (non-empty, at most 16 KiB); optional `thread` (to reply) or `range` (`{"start", "end"}` in UTF-8 byte offsets on character boundaries) | `{"thread", "comment"}` | `comments:write`, and `comment` permission in the workspace |
| `comments.resolve` | `document`, `thread`, `resolved` (boolean) | `{"thread", "resolved"}` | `comments:write`, and `comment` permission in the workspace |
| `folders.list` | `workspace`, optional | `[{"workspace", "folder", "parent", "path", "title"}]`, with `parent` and `path` as for documents | `documents:read` |
| `document.get` | `document` | `{"workspace", "document", "title", "type", "text"}` | `documents:read`, or the document is given, or is of one of the plugin's types in the workspace given |
| `document.create` | `workspace`, `parent` (a folder identifier, optional), `title`, `type` (optional), `text` (optional) | `{"document"}` | `documents:write`; without it, a document of one of the plugin's types at the top of the workspace given |
| `document.edit` | `document`, and either `text` (the whole new text) or `start`, `end` (UTF-8 byte offsets), and `insert` | `null` | `documents:write`, or the document is given and is of one of the plugin's types or shown in its preview (section 6.12) |
| `document.rename` | `document`, `title` | `null` | As for `document.edit` |
| `document.move` | `document`, `parent` (a folder identifier, or `null` for the top) | `null` | `documents:write` |
| `document.delete` | `document` | `null`; the document moves to the trash | `documents:write`, or the document is of one of the plugin's types in the workspace given |
| `folder.create` | `workspace`, `parent` (optional), `title` | `{"folder"}` | `documents:write` |
| `folder.rename`, `folder.move`, `folder.delete` | `folder`, and `title` or `parent` | `null`; a deleted folder moves to the trash with its contents | `documents:write` |
| `attachments.list` | `document` | `[{"attachment", "name", "type", "size"}]` | As for `document.get` |
| `attachment.get` | `attachment` | `{"name", "type", "content"}` (base64) | As for `document.get` of its document |
| `attachment.create` | `document`, `name`, `type`, `content` (base64) | `{"attachment", "link"}`, where `link` is Markdown that embeds it | As for `document.edit` |
| `attachment.delete` | `attachment` | `{"deleted"}` (boolean); detaches the attachment from its document and deletes unreferenced local cache chunks | As for `document.edit` |
| `data.get` | `place`: `{"document"}`, `{"workspace"}`, or `{"type_document"}` (section 6.8) | The stored JSON value, or `null` | None, for a workspace the user chose for the plugin, a document in one, or a document given |
| `data.set` | `place`, `value` | `null` | As for `data.get`, and permission to edit the resource |
| `data.patch` | `place`, `ops` (up to 1,000 fine-grained CRDT operations; section 6.8) | `null` | As for `data.set` |
| `view.update` | `instance`, `updates` (section 5.9) | `null` | The instance is a view of the plugin's that is shown |
| `view.timer` | `instance`, `id` (1..=64 non-control chars), `delay_ms` (`16..=3600000` one-shot, `50..=3600000` when `repeat` is `true`, or `null` to cancel), `repeat` (optional boolean) | `{}` | The instance is a view of the plugin's that is shown |
| `view.presence` | `instance`, `state` (JSON value at most 4 KiB, or `null` to clear/depart; section 5.9) | `{}` | The instance is a document-bound view of the plugin's that is shown (plus `personal_plugins` permission for personal plugins) |
| `workspace.open` | `document`, or `view`, the identifier of a view of the plugin's own (section 6.10); `place`, optional: `tab` (the focused tab, the default), `new_tab`, `right` (a pane to the right), `sidebar` or `left` (a sidebar, for a view), or `fullscreen` (section 6.18); `position`, optional: `{"heading"}`, `{"line"}`, or `{"offset"}`, with `select`, an optional `{"start", "end"}` | `null`; the client shows it once the request is answered | A document the plugin may read; only in answer to the user, in `command.run`, `choice.chosen`, `view.event`, or `decoration.activate`, or in the events `workspace.opened` and `folder.opened` |
| `workspace.tabs` | None | `[{"pane", "document", "view", "title", "active"}]`, for documents the plugin may read and its own views | None |
| `commands.list` | None | `[{"command", "title"}]`, the client's commands | None |
| `commands.run` | `command`, the identifier of a client command | `null`; the client runs it once the request is answered | Only in answer to the user, as for `workspace.open` |
| `settings.get` | None | The plugin's settings on the device, a JSON value | None |
| `settings.set` | `value` | `null` | None |
| `network.fetch` | See section 2.5 | See section 2.5 | `network:{origin}` of the URL |
| `network.stream` | See section 2.5 | `{"stream"}` (delivers `network.chunk` and `network.end`) | `network:{origin}` of the URL |
| `network.cancel` | `stream` | `{}` | None (cancels the plugin's own active stream; idempotent) |
| `credentials.get` | `name` | The stored string, or `null` | `credentials` |
| `credentials.set` | `name`, `value` (a string, or `null` to delete) | `null` | `credentials` |
| `notify` | `title`, `body` | `null` | `notifications` |
| `progress.set` | `label` (empty string clears), `current` (optional), `total` (optional) | `null` | None |
| `time.now` | None | The current time in milliseconds since 1970-01-01T00:00:00Z | None |
| `time.offset` | None | The offset of the device's local time from UTC now, in minutes east of UTC, such as `540` in Japan | None |
| `runtime.script` | None | `{"source": string \| null}`, the plugin's own `refmd-script` custom section | None |

### 2.5 Network requests

`network.fetch` performs one HTTP(S) request to a granted origin:

| Parameter | Content |
| --- | --- |
| `url` | An absolute `https://` URL without user information, or an explicit-port loopback `http://127.0.0.1:<port>`, `http://[::1]:<port>`, or `http://localhost:<port>` URL (`1 <= port <= 65535`) |
| `method` | `GET`, `HEAD`, `POST`, `PUT`, `PATCH`, or `DELETE` |
| `headers` | An object of header names and string values, optional |
| `body` | The request body in base64, optional |

The result is an object:

| Field | Content |
| --- | --- |
| `status` | The HTTP status code |
| `headers` | An object of the response's header names, in lower case, and values; repeated headers are joined with `, ` |
| `body` | The response body in base64 |

The client sends no cookies and no credentials of its own, and sets `Host`,
`Content-Length`, `Connection`, and `Cookie` itself, ignoring them in
`headers`. Remote plaintext `http://` and portless loopback `http://` URLs are
always rejected. To prevent DNS-rebinding and SSRF against the client itself:

- `localhost` is pinned directly to loopback addresses (`127.0.0.1` and `::1`)
  without consulting OS DNS;
- requests targeting RefMD's own server or web client origin—including across
  loopback aliases (`localhost`, `127.0.0.1`, `[::1]`) sharing the same
  port—are refused (`denied`);
- redirects to the same origin are followed (up to 5 hops), while redirects to
  another origin are never followed automatically.

Request and response bodies are limited to 64 MiB each. Each `network.fetch`
call waits up to 30 seconds (clamped to the active plugin request's remaining
60-second wall-clock deadline); a connection failure or 30-second server
timeout returns `failed` (or `limit` if the overall 60-second request deadline
expired).

In the web client, when browser-direct `fetch` / `XmlHttpRequest` is used, the
browser follows redirects before script code inspects them. When a request ends
on another origin, no cookies were sent and CORS had to permit it, and its
body is withheld: the plugin receives status `302` with the final `location`
header (or `denied` for streams), and can follow it only if granted that origin.

`network.stream` starts a host-managed streaming HTTP(S) response without
blocking the synchronous Wasm instance:

- It accepts the same `url`, `method`, `headers`, and `body` parameters as
  `network.fetch` (checked against the same `network:{origin}` grant,
  loopback/self-origin rules, and `personal_plugins` workspace permission), plus
  optional `format` (`"auto"`, `"sse"`, `"lines"`, or `"bytes"`) and optional
  `instance` (an open view instance owned by the plugin). `"auto"` resolves
  from the response `Content-Type` header (`text/event-stream` → `"sse"`,
  `application/x-ndjson` / `application/ndjson` / `application/jsonl` →
  `"lines"`, everything else → `"bytes"`).
- `network.stream` returns `{"stream": "<id>"}` immediately. As response bytes
  arrive, the host frames and coalesces them (flushing every 25 ms or 64 KiB)
  and invokes `refmd_handle` with `network.chunk`, followed by a final
  `network.end` (`done`: boolean, `reason`: `"eof"`, `"cancelled"`, `"timeout"`,
  `"limit"`, or `"failed"`, and `error`: `null` or the error code). When bound
  to `instance`, returning `{"updates": [...]}` from `network.chunk` or
  `network.end` applies those view updates directly.
- Each plugin may hold at most 4 concurrent streams; each framed SSE event or
  line is at most 1 MiB, and cumulative bytes per stream are at most 64 MiB.
  Streams enforce a 30-second initial response-header timeout, a 60-second idle
  timeout between chunks, and a 300-second maximum total lifetime. Calling
  `network.cancel` with `{"stream": "<id>"}`, closing the bound view
  (`view.close`), or disabling/unloading the plugin aborts the underlying HTTP
  connection immediately.

### 2.6 Document metadata

`documents.query` answers from what the client reads from each document's
Markdown, as its search and backlinks do, without the plugin reading every
document:

| Field | Content |
| --- | --- |
| `tags` | The document's tags, without `#` |
| `links` | `[{"document", "text"}]`, the RefMD documents it links to, with `document` `null` for a link to no document |
| `embeds` | `[{"target", "heading", "block_id", "alias", "width", "offset"}]`, embedded document/media references (`![[...]]`) |
| `block_ids` | `[{"id", "line", "offset"}]`, explicit Markdown block IDs (`^id`) |
| `headings` | `[{"level", "text", "offset"}]` |
| `front_matter` | The YAML front matter as a JSON object, or `null` |
| `tasks` | `[{"text", "done", "offset", "line"}]`, the task list items |
| `created`, `modified` | Times in milliseconds since 1970-01-01T00:00:00Z |
| `length` | The text's length in UTF-8 bytes |

A query over a workspace of 10,000 documents answers within the search target
of requirement 2.3.

### 2.7 Lifecycle

The client starts one instance of each enabled plugin when it is first needed,
and sends `plugin.activate` with the plugin's granted capabilities and its
settings. An instance that traps or exceeds a limit (section 7) is discarded,
and a new instance is started for the next request.

Every view a plugin shows is a view instance, named by `instance`, a string
the client assigns when it asks for the view with `view.open` or `render`
and keeps until it sends `view.close`. The plugin's state, such as which
entries a view shows, is kept in the plugin under the instance's name; after
a new plugin instance starts, the client asks for the shown views again.

## 3. Capabilities

Nothing is granted by default. A user grants capabilities to a plugin on each of
the user's devices, and the client checks them in every host function, once,
in the engine, independently of the WebAssembly engine.

| Capability | Allows |
| --- | --- |
| `documents:read` | Reading the documents of the workspaces the user chooses for the plugin, their metadata, link graph, revision history, comment threads, and attachments |
| `documents:write` | Changing, creating, renaming, moving, and deleting those documents and folders, and adding attachments, within the user's own permissions |
| `comments:write` | Creating comment threads, replying to threads, and resolving or reopening threads on documents in chosen workspaces (or given in the request), within the user's own `comment` permission |
| `network:{origin}` | HTTP(S) requests (`network.fetch`, `network.stream`) to one origin: `https://` followed by a host name and optional port (e.g. `https://api.github.com`), or explicit-port loopback `http://127.0.0.1:<port>`, `http://[::1]:<port>`, or `http://localhost:<port>` (`1 <= port <= 65535`) for local services on the user's device |
| `credentials` | Storing and reading the plugin's own secrets on the device |
| `notifications` | Showing notifications |

A plugin always has access to its own plugin data (section 6.8), its settings,
the current time and the local time zone's offset, and to the documents,
selections, and items it is given in a request, such as the source of a code
block it renders, the block around the caret for a key it handles, or what
is pasted. It also changes the text of a document of one of its own types it
is given, as its view does (section 6.11), and of a document its preview
shows (section 6.12). A view of its own (section 6.10) is given the workspace
shown, in which the plugin lists, creates, reads, changes, and deletes the
documents of its own types, and no others. A plugin opens documents and
views, and runs the client's commands, only in answer to the user (section
2.4). A plugin never receives private keys or symmetric keys.

A plugin whose servers the user chooses, such as a client for a self-hosted
service, declares `network:user` in its manifest instead of fixed origins. The
client then lets the user add origins to the plugin's grants, entered as an
origin or as any URL of it, and records each as `network:{origin}`. A plugin
can show the origin it needs in its own views, but cannot grant it.

Granting both `documents:read` and a network origin lets a plugin send
document plaintext to that origin. The client says so when the user grants the
second of the two (threat model, N13).

## 4. Manifest

```
{
  "id": "org.example.kanban",
  "name": "Kanban",
  "version": "1.2.0",
  "publisher": "Example",
  "description": "Boards made of Markdown lists.",
  "format": 1,
  "scope": "both",
  "capabilities": ["documents:read", "documents:write"],
  "messages": { "en": { "add-card": "Add a card" }, "ja": { "add-card": "カードを追加" } },
  "contributes": { ... }
}
```

`id` is a reverse domain name, `version` follows Semantic Versioning, and
`scope` declares where the plugin may be installed and managed: `"personal"`
(Settings → Plugins only), `"workspace"` (Workspace settings → Plugins only),
or `"both"` (default; independently installable in either scope). When a plugin
is listed in the active workspace's configuration, the workspace setting (ON or
OFF) and its per-workspace grants take precedence over personal settings
(`Workspace > Personal`); unlisted plugins fall back to personal settings.
`capabilities` lists the capabilities the plugin may ask for, where
`network:user` stands for origins the user chooses (section 3). For workspace
plugins, capabilities and allowed servers are granted per workspace; for
personal plugins, workspace document access (`documents:read`,
`documents:write`, `comments:write`), network access (`network.fetch`,
`network.stream`), and `view.presence` additionally require the member's role
to hold `personal_plugins` in that workspace. `format` is
the version of this specification's views and contributions the plugin is
written for; this document specifies format 1, and a client refuses to
install a plugin of a format it does not know. `contributes` declares the
contributions of section 6.

### 4.1 Internationalization (`locales/`)

Keep all user-facing strings in per-language JSON catalogs under `locales/`
so adding a new language only adds one file (no code changes and no editing
the manifest):

```text
my-plugin/
  manifest.json
  locales/
    en.json
    ja.json
  templates/
    board.html
  style.css
  src/lib.rs
```

1. **Manifest fields (`"$<key>"`):** Any user-facing text field in
   `manifest.json` (`name`, `description`, and contribution `title` / `name`
   fields) can reference a key in `locales/` with a leading `$`:
   ```json
   {
     "id": "org.example.kanban",
     "name": "$manifest.name",
     "description": "$manifest.description",
     "version": "1.0.0",
     "publisher": "Example",
     "format": 1,
     "contributes": {
       "commands": [{ "id": "open", "title": "$command.open", "icon": "kanban" }]
     }
   }
   ```
   Plain strings (`"Kanban"`) and inline objects (`{"en": "Kanban", "ja": "カンバン"}`)
   remain supported for small manifests, and `messages` in the manifest is
   merged with `refmd-locales` (with `refmd-locales` taking precedence per key).

2. **Locale catalogs (`locales/<tag>.json`):** Each file is a flat JSON object
   keyed by BCP 47 language tag (always include `en.json` as fallback).
   Placeholders use `%{name}`, and plural forms use CLDR suffixes (`.zero`,
   `.one`, `.other`, …):
   ```json
   {
     "manifest.name": "Kanban",
     "manifest.description": "Boards made of Markdown lists.",
     "command.open": "Open board",
     "add-card": "Add a card",
     "cards.one": "%{count} card",
     "cards.other": "%{count} cards"
   }
   ```

3. **Embedding in Rust (`refmd-sdk`):**
   ```rust
   refmd_sdk::manifest!(include_str!("../manifest.json"));
   refmd_sdk::locales! {
       "en" => include_str!("../locales/en.json"),
       "ja" => include_str!("../locales/ja.json"),
   }
   ```
   `locales!` embeds the `refmd-locales` custom section and generates a
   `locale` module (`locale::t`, `locale::t_with`, `locale::t_count`,
   `locale::t_count_with`) for dynamic strings inside Rust code. Plugins in
   other languages emit a UTF-8 JSON object `{"en":{...},"ja":{...}}` as the
   `refmd-locales` WebAssembly custom section.

4. **Using in templates:** Call `{{ t("add-card") }}`,
   `{{ t("hello", name=user) }}`, or `{{ t("cards", count=cards | length) }}`.
   Every lookup resolves in order: exact language tag (`ja-JP`) → base
   language (`ja`) → `"en"` → the key itself.

A contribution with an icon, such as a document type, a view, or a command
in the ribbon, gives it as `icon`: the name of a Lucide icon, such as
`calendar` or `kanban`, from the set the clients carry, which `refmd-icon`
draws too (section 5.7); or the plugin's own SVG markup, at most 32 KiB,
which the client sanitizes as other images (section 5.8) and draws in the
color of the text around it, as its own icons, so that it follows the theme.
Anything else is drawn as a puzzle piece.

## 5. Views

A view is what a plugin shows in the client: a dialog, a pane beside a
document, a document of its own type, a view of its own in a tab or a
sidebar, a rendered code block, an inline part of a document, a preview, a
status bar item, a header above a document, a part inside the editor, a
popover, or its settings. A plugin answers with data and the name of a
template; the client fills the template with the data, which gives markup in
a subset of HTML, styles it with the plugin's stylesheet, a subset of CSS,
and the theme, and draws it with its own interface engine. A plugin's code
never runs in the window, and its views are drawn like the client's own:
text fields, keyboard operation, focus, and accessibility are the client's.

### 5.1 View answers

```
{ "template": "timeline", "data": { "entries": [ ... ], "tags": [ ... ] } }

{ "updates": [
    { "action": "replace", "target": "entry:42", "template": "entry", "data": { ... } },
    { "action": "prepend", "target": "entries", "template": "entry", "data": { ... } },
    { "action": "remove", "target": "entry:13" }
] }
```

A view answer is either a whole view, the output of `template` filled with
`data`, which replaces what the view shows, or `updates`, which change parts
of it (section 5.9). A whole view in a tab may also carry `title`, the tab's
title, and `actions`, an array of `{"id", "title", "icon"}` shown as buttons
in the pane's header, which send `click` events with their `id`.

`place` in `view.open` says where the view is shown:

| `place` | View | Section |
| --- | --- | --- |
| `dialog` | A command's view | 6.1 |
| `popover` | A view beside a decoration | 6.5 |
| `pane` | A pane beside the focused document | 6.5 |
| `document` | A document of the plugin's type | 6.11 |
| `tab`, `sidebar`, `left` | A view of the plugin's own | 6.10 |
| `block` | A rendered code block | 6.3 |
| `inline` | A part of a document's text | 6.4 |
| `widget` | A part inside the plain Markdown editor | 6.5 |
| `preview` | A preview of a Markdown document | 6.12 |
| `status` | A status bar item | 6.13 |
| `header` | A header above a document | 6.14 |
| `settings` | The plugin's settings | 6.16 |
| `attachment` | An attachment the plugin views | 6.19 |
| `fullscreen` | A view shown over the window | 6.18 |

### 5.2 Templates

Templates use Jinja syntax. The client fills a template with the answer's
`data`, whose keys are the template's variables, and with `language`, the
interface language tag, and `theme`, the theme in use (section 5.12):

```
<ul id="entries" class="entries">
  {% for entry in entries %}
    {% include "entry" %}
  {% else %}
    <li class="empty">{{ t("no-entries") }}</li>
  {% endfor %}
</ul>
```

- `{{ expression }}` writes a value, always escaped as text, so that data
  never becomes markup: markup comes only from the plugin's templates.
- Statements are `if`, `elif`, `else`, `for` (with `loop.index`,
  `loop.first`, `loop.last`, and `else`), `set`, `include`, `macro`, `call`,
  and `raw`; `{# ... #}` is a comment.
- Expressions have literals, lists, objects, attribute and item access,
  arithmetic, comparisons, `and`, `or`, `not`, `in`, `~` (concatenation),
  and the conditional `a if b else c`.
- The filters are `abs`, `batch`, `capitalize`, `default` (alias `d`), `dictsort`,
  `first`, `float`, `groupby`, `indent`, `int`, `items`, `join`, `last`,
  `length` (alias `count`), `lines`, `list`, `lower`, `map`, `max`, `min`, `reject`,
  `rejectattr`, `replace`, `reverse`, `round`, `select`, `selectattr`,
  `slice`, `sort`, `split`, `string`, `sum`, `title`, `tojson`, `trim`,
  `unique`, `upper`, and `urlencode`, plus the `range(...)` function and the
  client's `date` filter (which formats a Unix millisecond timestamp in local
  time with `strftime` fields, such as `{{ entry.time | date("%Y/%m/%d %H:%M") }}`).
- The tests are `defined`, `undefined`, `none`, `true`, `false`, `number`,
  `string`, `sequence`, `mapping`, `even`, `odd`, `divisibleby`,
  `startingwith`, `endingwith`, `in`, and the comparisons.
- `t(key, ...)` writes the plugin's message `key` (section 4.1) in the interface
  language, or its base language, or English, or `key`. Named arguments replace
  `%{name}` placeholders, and when `count` is passed, CLDR plural keys
  (`<key>.one`, `<key>.other`, …) are chosen automatically when defined.

A template that fails, as with an unknown filter or a template that includes
itself without end, leaves its view showing that the plugin's view could not
be shown, with the plugin's name; the error is in the plugin's report
(section 9.1).

### 5.3 Markup

The filled template is read as HTML is read by browsers, which accept
markup that is not well formed, and the client draws these elements:

| Kind | Elements | Drawn as |
| --- | --- | --- |
| Boxes | `div`, `section`, `article`, `aside`, `header`, `footer`, `main`, `nav`, `form`, `figure`, `figcaption` | Boxes |
| Text | `p`, `span`, `h1` to `h6`, `strong`, `b`, `em`, `i`, `u`, `s`, `code`, `pre`, `small`, `mark`, `blockquote`, `label`, `time`, `br`, `hr` | Text, with the default styles of section 5.6 |
| Lists | `ul`, `ol`, `li` | Boxes with markers |
| Controls | `button`; `input` of type `text`, `search`, `password`, `number`, `checkbox`, or `radio`; `textarea`; `select` with `option` | The client's controls (section 5.5) |
| Disclosure | `details` with `summary` | Opened and closed by the client |
| Links | `a` | Section 5.8 |
| Images | `img`, `svg` | Section 5.8 |
| Menus and popovers | `refmd-menu`, and any element with `popover` | Section 5.4 |
| Client parts | `refmd-icon`, `refmd-markdown`, `refmd-list`, `refmd-timer`, `refmd-clock`, `refmd-audio` | Section 5.7 |

Other elements are drawn as their content. `script`, `style`, `iframe`,
`object`, `embed`, `video`, `audio`, `canvas`, `template`, `noscript`, `link`,
`meta`, `title`, `head`, `frame`, and `frameset` elements are left out with
their content, as are attributes that are not listed here, such as the event
handler attributes `onclick` and the like. The client lists what it left out
in the plugin's report (section 9.1).

Elements take these attributes:

- `id`, which names the element for events and updates; unique in a view, of
  letters, digits, `_`, `-`, `.`, and `:`, at most 128 bytes;
- `class`, `style` (declarations of section 5.6), `hidden`, `title` (shown as
  a tooltip), `lang`, `dir`, and `tabindex` (`0` or `-1`);
- `role` and the `aria-` attributes `label`, `labelledby`, `describedby`,
  `expanded`, `pressed`, `selected`, `checked`, `current`, `live`, `hidden`,
  `level`, `setsize`, and `posinset`;
- `draggable`, `popover`, `popovertarget`, and `data-` attributes, of which
  the client reads `data-events`, `data-keys`, `data-drag`, `data-drop`,
  `data-hover`, `data-context`, `data-action`, `data-suggest`, and
  `data-target` (sections 5.4 and 5.8);
- for controls, `value`, `checked`, `disabled`, `placeholder`, `type`,
  `name`, `rows`, `min`, `max`, `step`, `selected`, and `for`; for links and
  images, `href`, `src`, `alt`, `width`, and `height`; `attachment`, `loop`,
  and `controls` for `refmd-audio`; `open` for `details` and `datetime` for
  `time`.

### 5.4 Events

What the user does in a view is sent to the plugin as `view.event`, with
`event`:

```
{ "target": "entry:42", "type": "click", "value": null,
  "fields": { "draft": "Call the printer" }, "modifiers": [] }
```

| `type` | Sent when | From | `value` |
| --- | --- | --- | --- |
| `click` | The element is activated: clicked, or Enter or Space with focus on it | `button`, `a` without `href`, `summary`, and elements whose `data-events` has `click` | `null` |
| `dblclick` | The element is double-clicked | Elements whose `data-events` has `dblclick` | `null` |
| `change` | A field's value changed and the field lost focus, Enter was pressed in a single-line field, a checkbox or radio button was toggled, or an option was chosen | `input`, `textarea`, `select` | The value: text, a boolean, or the option's value |
| `input` | A field's text changed as it is typed, at most every 100 ms | Fields whose `data-events` has `input` | The text |
| `submit` | Enter in a single-line field of the form, or a `button` of type `submit` in it | `form` | `null` |
| `key` | A key named in `data-keys`, such as `ArrowDown`, `Enter`, or `Ctrl+K`, is pressed with focus on the element or inside it | Elements with `data-keys` | The key |
| `drop` | A dragged element is dropped (see below) | Elements with `data-drop` | `{"drag", "index"}`, or `{"drag", "x", "y"}` |
| `toggle` | A `details` element opens or closes | `details` whose `data-events` has `toggle` | `true` when open |
| `visible` | The element is scrolled into view | Elements whose `data-events` has `visible` | `null` |
| `end` | A countdown reaches zero | `refmd-timer` | `null` |
| `pointerdown`, `pointermove`, `pointerup` | Pointer interaction on the element (`pointermove` coalesced per frame) | Elements whose `data-events` names them | `{"x", "y", "button"}` (element-local coordinates) |
| `wheel` | Scroll/zoom wheel input over the element (coalesced per frame) | Elements whose `data-events` has `wheel` | `{"x", "y", "dx", "dy"}` (element-local coordinates) |
| `resize` | The element's laid-out dimensions changed (coalesced per frame) | Elements whose `data-events` has `resize` | `{"width", "height"}` |
| `checkbox` | A GFM task checkbox inside `<refmd-markdown>` was toggled | `refmd-markdown` whose `data-events` has `checkbox` | `{"index", "checked"}` |
| `play`, `pause`, `ended` | Audio playback started, paused, or reached the end of the track | `refmd-audio` whose `data-events` names them | `null` |
| `timer` | A view-scoped timer scheduled with `view.timer` fired | `view.timer` (`target` is the timer's `id`) | `{"id", "repeat"}` |

`target` is the element's `id`; an element without one sends nothing.
`fields` holds the value of every field of the view whose value changed since
it was last sent. `modifiers` lists the keys held: `shift`, `ctrl`, `alt`,
and `meta`.

A view's events are sent one at a time, in the order they happened, and the
client shows each answer before sending the next. A field whose value the
user has not changed since it was sent takes the value the plugin returns,
also while it has focus, as a field emptied after the button beside it used
its text.

- **Menus.** `refmd-menu` holds `button` elements, as items, and `hr`
  elements, as separators. It is opened by a `button` whose `popovertarget`
  is its `id`, or, with `data-context` on its parent, as the parent's context
  menu, by a right click, the menu key, or Shift+F10. The client draws it as
  its own menus and sends `click` with the chosen item's `id`.
- **Popovers.** An element with `popover` is hidden until a `button` with its
  `id` as `popovertarget` opens it, or while the pointer rests on, or the
  focus is in, an element whose `data-hover` is its `id`. It is drawn beside
  that element, above the view; Escape closes it.
- **Dragging.** An element with `draggable="true"` and `data-drag`, a kind
  such as `card`, can be dropped on an element whose `data-drop` lists the
  kind. The client shows where it would land among the target's children and
  sends `drop` with the dragged element's `id` and that position; with
  `data-drop` ending in `free`, as `data-drop="note free"`, it sends the
  position in pixels inside the target instead, as for notes on a board.
  Every draggable element also offers Move to… in its context menu, which
  lists the targets and positions, so that dragging needs no pointer
  (requirement 2.5).

### 5.5 Controls

Fields, checkboxes, radio buttons, and choices are the client's controls:
typing, the caret and selection, input methods and their composition, undo,
the clipboard, and spelling are the client's, as in its own fields. A plugin
gives a field its value, and the stylesheet styles the field's box and text;
the plugin receives the value with `change`, `input`, and `fields`. A field's
`value` is shown when the field appears; afterwards the field takes the value
the plugin returns, unless the user has changed it since it was last sent,
and keeps what the user does with it across answers (section 5.9).

### 5.6 Stylesheet

A plugin styles its views with its stylesheet, the `refmd-style` section, and
with `style` attributes, in the language of themes ([Themes](themes.md),
section 4), with these differences:

- Selectors name elements (`li`), classes (`.entry`), identifiers
  (`#entries`), and attributes (`[draggable]`), joined by descendant and
  child combinators. The states are those of themes, with `:focus-within`,
  `:first-child`, `:last-child`, and `:empty`.
- The stylesheet applies to the plugin's views and nothing else, without a
  prefix: `.entry { padding: 12px }` styles the plugin's entries only.
- `@media (min-width: …)` and `@media (max-width: …)` compare with the view's
  width, as a page compares with its window, so that a view can show columns
  only where it is wide enough. `prefers-color-scheme` selects rules by the
  appearance in use, as for themes.
- Lengths are also in `em`, and in `vw` and `vh`, hundredths of the view's
  width and height.
- `list-style-type` (`none`, `disc`, `decimal`) applies to lists.
- `url()` takes `data:` URLs and attachments (section 5.8) only.

Rules apply in this order, later ones winning: the client's default
stylesheet, the plugin's stylesheet, `style` attributes, the theme's rules,
and the theme's settings. The client's default stylesheet gives the elements
of section 5.3 their usual look, written with the theme's variables, such as
headings in larger sizes, paragraphs with space between them, and buttons
and fields in the theme's colors with its radius. It is published with the
clients, so that a plugin's author can open a template's output in a browser
with it and see the view as the client draws it. The limits and contrast
measurement of themes apply to plugin views ([Themes](themes.md), section 8),
and themes style plugin views as section 10 of Themes describes.

Transitions, animations, transforms, fixed and sticky positions, stacking
order, pseudo-elements, `calc()`, and other at-rules are not supported; a
rule that uses them is left out and reported (section 9.1). A view is drawn
within its place, which clips what extends beyond it.

### 5.7 Client parts

These elements are parts the client draws itself:

| Element | Attributes | What it is |
| --- | --- | --- |
| `refmd-icon` | `name`, a Lucide icon of the clients' set (section 4); `label`, optional | An icon in the color of the text around it, named by `label` for screen readers, or decorative without it |
| `refmd-markdown` | `document`, optional, the document its links and attachments belong to; `marks`, optional, a regular expression, with `mark-class`; `data-events="checkbox dblclick"` | Markdown, the element's text, drawn as the client draws the view of a document. Text matching `marks`, outside code and URLs/links, is drawn with the class `mark-class`, and, when the element has an `id`, a click on it sends a `click` event whose `target` is the element's `id` and whose `value` is the matched text, as for tags in an entry. With `data-events="checkbox"`, clicking a task-list checkbox sends a `checkbox` event with `{"index", "checked"}`. |
| `refmd-list` | `items`, the name of an array in the data; `template`; `key`, the name of each item's identifier | A long list, drawn as it is scrolled: the client fills `template` with each item it shows, as the variable `item`, so that a list of thousands of items costs only what is visible. Updates add, replace, and remove items by their key (section 5.9). Views that embed a `refmd-list` declare `overflow-y: hidden` on their root container when they want the list itself to own vertical scrolling. |
| `refmd-timer` | `from` or `until`, a time in milliseconds since 1970-01-01T00:00:00Z; `format`, `strftime` fields | The time elapsed since `from`, or left until `until`, updated by the client every second; it sends `end` when a countdown reaches zero |
| `refmd-clock` | `format` | The local time, updated by the client |
| `refmd-audio` | `attachment`, an attachment ID or `./attachments/<id>` path belonging to the view's bound document; `loop`, optional boolean; `data-events="play pause ended"` | A client-drawn audio player bar (play/pause, seek bar, elapsed/duration time, mute, and loop toggle). Plays decrypted attachment bytes (at most 64 MiB) strictly from memory without temporary files (threat model, C4); external URLs and attachments of other documents are refused, and raw HTML `<audio>` remains dropped (C11). |

Regular expressions are those of Rust's `regex` crate, which run in time
linear in the text, at most 1 KiB long.

### 5.8 Links and images

- **Links.** `href` is a link to a RefMD document, `refmd:` followed by its
  identifier, which opens it, or an `https:` address of an origin the plugin
  was granted, which opens after the user confirms it, as other links do
  (threat model, C11). Other addresses are refused. Inside `refmd-markdown`
  rendered in a document-bound view (`document`, `preview`, `pane`, or
  `fullscreen` bound to a document) by any plugin (preinstalled or
  third-party), links follow the same standard document policy uniformly:
  full-URL confirmation dialog for `http`/`https`/`mailto`, host-resolved
  `[[wikilinks]]` (which never expose workspace data back to the plugin), and
  attachments strictly scoped to the open document. In non-document views
  (`dialog`, `header`, `status`), external links remain confined to granted
  origins and `[[wikilinks]]` require `documents:read`.
- **Host-mediated document pickers.** In editable document-bound views, any
  plugin (preinstalled or third-party) may opt in to host-mediated user-choice
  pickers without `documents:read`: `<button data-action="attach">` opens the
  host file picker and encrypts/attaches the chosen file to the open document;
  `<textarea data-suggest="wikilinks">` (when the user types `[[`) and
  `<button data-action="wikilink" data-target="...">` open the host document
  picker and insert only the single `[[Title]]` the user chooses into the
  target field.
- **Images.** `src` is a `data:` URL of a PNG, JPEG, GIF, WebP, or SVG image,
  or `attachment:` followed by an attachment of a document the plugin may
  read; `svg` elements are inline SVG. The client never fetches an image from
  a server (C11). It removes scripts, event handler attributes,
  `foreignObject` elements, and references to anything outside an SVG image,
  whatever namespace prefix an attribute carries; it keeps embedded PNG, JPEG,
  GIF, and WebP images only when their header shows a bounded size, and scales
  an image larger than 4096 pixels in either direction down to fit.

### 5.9 Updates and state

Each update names an element by `target`, its `id`, and fills `template`
with `data` where it needs markup:

| `action` | Effect |
| --- | --- |
| `replace` | Replaces the element with the markup; for a `refmd-list`, with `key`, replaces the item of that key with `data` |
| `update` | Replaces the element's content with the markup |
| `append`, `prepend` | Adds the markup at the end or the start of the element's content; for a `refmd-list`, adds the items of `data`, an array, at its end or start |
| `before`, `after` | Adds the markup before or after the element |
| `remove` | Removes the element; for a `refmd-list`, with `key`, removes the item of that key |
| `attributes` | Sets the attributes in `attributes`, an object of names and values, where `null` removes one, as to change a class without drawing the element again |
| `scroll` | Scrolls the element into view |
| `focus` | Moves the focus to the element |

Updates apply in order; one whose target is missing is left out and
reported. A whole view replaces the shown view in the same way: elements of
the new markup with the `id` of shown elements of the same kind take their
place, and elements without an `id` match by their position.

An element that takes the place of one with its `id` keeps what the user did
with it: a field's text, caret, selection, and composition in progress, the
scroll position, whether a `details` element or a menu is open, and the
focus. So a plugin may answer every event with its whole view, and the user
loses nothing; updates draw less, which matters for large views.

`view.update` applies updates to a view outside of its events, as when a
background task fetched new data, a `documents.changed` event changed what a
view of all documents shows, or an event of one view changes another.

`view.timer` schedules or cancels (`delay_ms: null`) short-period or one-shot
timers scoped to an open view `instance` (at most 16 concurrent timers per
view; `16..=3,600,000` ms for one-shot, `50..=3,600,000` ms when `repeat` is
`true`). Repeating ticks coalesce while the plugin is busy so queues cannot
build up, and all timers of a view are cancelled automatically when the view
closes.

`view.presence` broadcasts ephemeral per-view collaborator state (such as a
board cursor or selected card ID, at most 4 KiB of JSON, throttled to 10 Hz,
or `null` to clear) on document-bound views. Payloads are end-to-end encrypted
with the document's key via `PresenceV2` over the resource's existing realtime
channel (zero server inspection) and delivered via the `view.presence` client
request strictly to peers currently viewing the exact same
`(document, plugin, view)` tuple. Peer entries expire after 30 seconds without
refresh and depart automatically when the view closes or switches documents.

### 5.10 Interactive 2D surfaces

Plugins build interactive 2D surfaces—such as whiteboards, node graphs, or
JSON Canvas boards—from standard public primitives: positioned HTML containers
(`position: absolute`), inline `<svg>` layers, `<refmd-markdown>` cards, and
element-local `data-events="pointerdown pointermove pointerup wheel"` events
(section 5.4). Preinstalled and third-party plugins use the exact same surface
primitives and public SDK; there is no canvas-specific host widget.

### 5.11 Accessibility

The client gives elements their roles: headings, lists, links, buttons,
fields, and the roles and `aria-` attributes the markup gives. An element
that sends `click` but is not a control is focusable and is activated with
Enter or Space. The focus moves through the view in the order of the markup.
Contrast adjustments for plugin views are recorded under the active theme's
contrast checks ([Themes](themes.md), section 8).

### 5.12 Theme

`view.open`, `view.theme`, and `render` carry the theme in use as `theme`,
which templates also receive:

```json
{ "mode": "dark",
  "colors": { "background": "#1e2128", "foreground": "#e6e8eb",
              "muted": "#9aa1ab", "accent": "#5e81ac", "border": "#3b4048",
              "success": "#7fb37a", "warning": "#e0b25c", "danger": "#e06c75" },
  "fonts": { "text": "IBM Plex Sans", "mono": "IBM Plex Mono" } }
```

so that images, such as diagrams, use the theme's colors. When the theme
changes, the client renders again and sends `view.theme` with the new `theme`
to each view; the plugin may answer with an updated view. Stylesheets follow
the theme by themselves with its variables (section 5.6).

## 6. Contributions

### 6.1 Commands

```
"commands": [{ "id": "kanban.new-board", "title": "New board",
               "icon": "kanban", "ribbon": true, "menus": ["folder", "editor"] }]
```

Commands appear in the command palette. The client
sends `command.run` with the command and the active document and selection,
which the request gives the plugin, and the workspace shown, in which it may
use the documents of its own types (section 3). A command may also be:

- in the ribbon, with `ribbon`, as a button of its `icon` (section 4);
- in `menus`:

  | Menu | Where | The command runs on |
  | --- | --- | --- |
  | `file`, `folder` | The file tree's menus of a document and of a folder | The row's document or folder, which the request gives |
  | `document` | The document menu of a pane | The active document and selection |
  | `editor` | The plain Markdown editor's menu | The active document and selection |
  | `selection` | A toolbar shown above a selection in the editors, as a button of its `icon` | The active document and selection |
  | `toolbar` | A toolbar above the editor, which the user shows or hides | The active document and selection |
  | `pane` | The pane's header, as a button of its `icon` | The active document |
  | `tab` | A tab's menu | The tab's document |
  | `tag` | The menu of a tag, in the document list's tags and in a document | `tag`, the tag |
  | `link` | The menu of a link in the editors | `link`, the link's address, and the document |
  | `attachment` | The menu of an attachment | `attachment` and its document |

A command answers with nothing, a view in a dialog, or a choice (section 6.2).

### 6.2 Choices

```
{ "choice": { "id": "template", "placeholder": "Choose a template",
              "items": [{ "id": "daily", "label": "Daily note", "detail": "Templates/Daily" }],
              "search": "filter" } }
```

A choice is a dialog in which the user types to narrow a list and chooses
an item, as the command palette does. Items have `id`, `label`, and
optionally `detail` and `icon`. With `search` `filter`, the client narrows
the items as the user types; with `dynamic`, it sends `choice.query` with the
text typed, at most every 50 ms and only the latest when the plugin is busy,
and shows the items the plugin returns, as for a search of the plugin's own.
With `text` `true`, the typed text can be chosen itself, so that a choice
without items asks for a line of text. Choosing sends `choice.chosen`, which
may answer with another choice, so that a plugin asks one question after
another; Escape closes the dialog and sends nothing.

### 6.3 Renderers

```
"renderers": [{ "language": "mermaid" }]
```

A renderer draws a fenced code block of a language. The client sends `render`
with the source, the document, the theme, and the available width, and the
plugin returns SVG, which the client sanitizes (section 5.8) and draws, or a
view answer, whose events and updates work as for other views, as for a
table of documents the block queries or a button in the document. Rendering
is cached by source, theme, and width; a renderer whose output depends on
other documents updates it with `view.update`, as on `documents.changed`.

### 6.4 Inline parts

```
"inline": [{ "id": "dice", "pattern": "`dice: [^`]+`" }]
```

An inline part changes how text matching `pattern` is drawn in the view of a
document and in rendered editing; the plain Markdown editor shows the text as
written, with the plugin's decorations (section 6.5). The client finds the
matches outside code blocks of a document it draws and sends
`inline.render` with all of them; the plugin answers `results`, one for each
match, in order:

- `{"class"}`, the text drawn with a class of the plugin's stylesheet, as
  for tags; with `click` `true`, a click on it sends `view.event` with
  `view`, the inline part's identifier, `document`, and an event whose
  `value` is the matched text;
- `{"template", "data"}`, the text replaced with a small view, as a dice roll
  with a button that rolls again, or a field bound to the front matter;
- `null`, the text drawn as it is.

### 6.5 Editor extensions

```
"editor": { "panes": [{ "id": "outline", "title": "Outline" }], "decorations": true,
            "insertions": true,
            "keys": [{ "key": "tab", "context": ["table"] }],
            "paste": ["text/uri-list", "image/*"] }
```

- **Panes.** The command palette offers Show and Hide followed by the pane's
  title. A shown pane is beside the focused tab's document, with the view the
  plugin returns for `view.open` with `view`, the pane's identifier, and
  `document`, the active document, which its requests give the plugin. The
  client asks for the view again when another document becomes active and
  after the active document is saved.
- **Decorations.** The client asks each plugin that declares `decorations`
  when a document becomes active and after it is saved, with
  `editor.decorate`. A decoration is `{"start", "end", "style"}`, where
  `style` is `emphasis`, `muted`, `highlight`, `info`, `warning`, or
  `error`, and optionally `id`. The client keeps at most 10,000 decorations
  from each plugin, and leaves out ranges that are empty, outside the text,
  or not at character boundaries, and unknown styles. It draws them over the
  Markdown source and over the block being edited in rendered editing, in
  its own colors: `emphasis` in a heavier weight, `muted` in the muted text
  color, `highlight` with a highlighted background, and `info`, `warning`,
  and `error` underlined, the last two with a wavy line. A decoration with an
  `id` is activated by a click on it, or by a command with the caret in it,
  which sends `decoration.activate`; the plugin may answer with a view shown
  beside it, as suggestions for a misspelled word whose buttons replace it.
  Decorations follow the user's edits until the next answer replaces them,
  and change nothing else: not the text, its layout, or selection.
- **Keys.** A key in `keys` with a `context` (`table`, `list`, `code`,
  `math`, `front_matter`, `heading`, `paragraph`, or `any`) is sent to the
  plugin as `editor.key` when it is pressed in the plain Markdown editor with
  the caret in that context, with the block around the caret, before the
  editor acts on it. The plugin answers `{"handled": true}` with `edits`
  (`{"start", "end", "insert"}`) and the new `selection`, which the editor
  applies as one step that undo reverts, or `{"handled": false}`, and the
  editor acts on the key as usual, as it also does when the answer takes
  more than 100 ms. Keys include printable characters, so that a plugin can
  expand what is typed.
- **Paste and drop.** For the types in `paste`, pasting or dropping into the
  plain Markdown editor sends `editor.paste` with `items`, each with `type`
  and `text` or `content` (base64), before the editor inserts them. The
  plugin answers `{"handled": true}` with `insert`, the text to insert in
  place of the selection, and `attachments` (`{"name", "type", "content"}`)
  to add to the document first, whose links `insert` may hold as
  `{{attachment:1}}` for the first; or `{"handled": false}`, and the editor
  pastes as usual. The paste waits for the answer, within the request's
  limits.
- **Insertions.** A command receives the active document and the selection.
  The plugin inserts text with `document.edit` and `start`, `end`, and
  `insert`, which needs `documents:write` for the document's workspace. When
  the plugin declares `insertions` and the document was given in the
  request, the client shows the new text and puts the caret after the
  inserted text.

### 6.6 Completion

```
"completion": [{ "id": "people", "trigger": "@" }, { "id": "words", "trigger": "word" }]
```

As the user types in the plain Markdown editor or in rendered editing, after
`trigger`, a string such as `@` or `[[`, or, with `word`, in any word, the
client sends `completion.query` with the text typed since the trigger, at
most every 50 ms and only the latest when the plugin is busy. The plugin
returns `items` with `label`, optionally `detail` and `icon`, and `insert`,
the text that replaces the trigger and the query. The client shows them in a
list under the caret, with its own completions; Enter or Tab inserts the
chosen one.

### 6.7 Document processing

```
"processing": [{ "id": "format", "title": "Format document" },
               { "id": "import-opml", "kind": "import", "extensions": ["opml"] },
               { "id": "export-pdf", "kind": "export", "extension": "pdf" }]
```

Conversions receive a document and return a new text. Import formats receive
file contents and return Markdown documents; export formats receive a document
and return file contents, which the user saves. Export produces plaintext
outside the client, as for built-in export.

- `kind` is `convert` (the default), `import` with `extensions`, or `export`
  with `extension`; extensions are letters and digits without the dot. A
  processor without `title` is named after its format, such as Export as
  PDF…. The command palette offers every processor; the document menu offers
  conversions and export formats for a Markdown document, and the client's
  import and export offer the formats beside its own.
- A conversion's request gives the plugin the document. The client saves the
  document first and replaces its text with the returned `text` as one edit,
  which others receive as a change.
- An import returns `documents`, each with `path`, folder titles and the
  document's title joined by `/`, without empty, `.`, or `..` parts, `text`,
  and optionally `attachments` (`{"name", "type", "content"}`), whose links
  the text holds as `{{attachment:1}}` for the first. The client creates the
  documents, their folders, and their attachments in the folder shown, or at
  the top of the workspace, and refuses an answer of more than 10,000
  documents or 64 MiB of text, or attachments larger than the client's own
  limit.
- An export's `name` is a file name without `/`, `\`, or `:`; the client
  names the file `export` otherwise, adds the format's extension if the name
  lacks it, and refuses a file of more than 64 MiB. It saves the file where
  the user chooses. Exports run within the standard request CPU limit
  (section 7).

### 6.8 Plugin data

A plugin stores data in the three places of the
[key hierarchy](../architecture/crypto/key-hierarchy.md), section 6.8:

- data attached to a document, in the document's collaborative state under the
  plugin's identifier;
- the collaborative state of documents of its own types;
- a plugin data resource of each workspace, shared by the workspace's members.

The host functions `data.get`, `data.set`, and `data.patch` (section 2.4) read
and mutate structured JSON data in these places. Values are stored directly as
nested mergeable Loro CRDT containers (`LoroMap` for JSON objects,
`LoroMovableList` for JSON arrays, `LoroText` for text fields spliced via
`text_splice`, and Loro primitives at scalar leaves), so concurrent edits on
different devices merge deterministically without clobbering sibling fields.
Changes are encrypted, signed, and synchronized like documents, and require
the permissions for editing the resource that holds them.

`data.patch` applies an array `ops` (at most 1,000 operations per call, maximum
container nesting depth 32), where each operation's `path` is an array of map
keys (strings) and list indices (non-negative integers):

| `op` | Fields | Effect |
| --- | --- | --- |
| `set` | `path`, `value` | Sets the value at `path` (creating intermediate maps as needed; at `[]`, sets the root value) |
| `merge` | `path`, `value` (JSON object) | Shallow-merges each key of `value` into the map at `path` |
| `delete` | `path` | Deletes the map entry or removes the list element named by `path` |
| `list_insert` | `path`, `index`, `value` | Inserts `value` at `index` (`0..=len`) in the `LoroMovableList` at `path` |
| `list_push` | `path`, `value` | Appends `value` to the `LoroMovableList` at `path` (creating it if absent) |
| `list_remove` | `path`, `index` | Removes the element at `index` from the list at `path` |
| `list_move` | `path`, `from`, `to` | Moves an element within the `LoroMovableList` at `path` while preserving its identity |
| `text_splice` | `path`, `index` (UTF-8 byte offset), `delete` (UTF-8 byte length), `insert` | Splices `LoroText` at `path` for character-level concurrent text merging |

When `data.set` is called with a JSON object over an existing map, the engine
diffs keys and leaves so unchanged fields are not re-written. Serialized plugin
data per plugin is limited to 64 KiB on `document` and 8 MiB on `type_document`
and `workspace`.

The place `type_document` names a document of one of the plugin's own types
(section 6.11); `document` names any document.

A plugin reaches plugin data only in the workspaces the user chose for it
(section 3), or in a document given in the request. Otherwise a plugin
allowed to read one workspace could copy its text into the plugin data of
another workspace, where that workspace's members would receive it.

### 6.9 Background tasks

```
"tasks": [{ "id": "sync", "interval_minutes": 15 }]
```

While a workbench of either client is open, the client sends `task.run` to
each enabled plugin at the interval its task declares, which is at least one
minute, within the limits of section 7: a task first runs one interval after
the workbench opens or the plugin is turned on, and runs again one interval
after its last run started. The client looks for due tasks each minute and
runs them one after another, so that runs of one task never overlap. A task
that fails is tried again at its next interval. A task shows what it found
in open views with `view.update`.

### 6.10 Views of a plugin's own

```
"views": [{ "id": "timeline", "title": "Timeline", "icon": "clock", "place": "sidebar" }]
```

A plugin may have views of its own, not of a document, such as a timeline
of all its documents, a calendar, or another way to browse documents. Open
followed by the view's title in the command palette opens one in its place:

- `tab`, the default, in a tab;
- `sidebar`, in the right sidebar, whose header has a button for it with its
  `icon`;
- `left`, in the left sidebar, whose header has a button for it beside the
  document tree, so that a plugin can offer another way to browse documents.

`workspace.open` opens one in any of them. The client asks for the view with
`view.open` and `view`, the view's identifier, and `workspace`, the
workspace shown, which its requests give the plugin (section 3), and asks
again when another workspace is shown. A tab of a view whose plugin is
missing says which plugin it needs.

### 6.11 Document types

```
"document_types": [{ "id": "board", "name": "Board", "extension": "board" }]
```

A document of a plugin-defined type opens in the plugin's view.
Its collaborative state holds the plugin's data. Clients without the plugin show
which plugin the document needs (F-EXT-6).

- A document's type, in its encrypted metadata, is the plugin's identifier
  and the type's identifier joined by `/`, such as `org.example.kanban/board`.
  Identifiers of contributions are not empty and contain no `/`.
- New followed by the type's name, for each type of a plugin that is turned
  on, creates a document of the type, titled with its name: in the folder
  shown from the command palette and from a new, empty tab, in the folder from
  a folder's menu in the file tree, and at the top of the workspace from the
  tree's menu below its rows, with the type's `icon` (section 4). A plugin
  creates one with `document.create`, giving `type` as its type's identifier,
  with or without its own prefix; a plugin creates only Markdown documents and
  documents of its own types.
- The document opens in a tab that shows the view the plugin returns for
  `view.open` with `view`, the type's identifier, `place` `document`, and
  `document`. The view's requests give the plugin the document, which it may
  read and edit, and whose state it keeps with `data.get`, `data.set`, and
  `data.patch` under the place `type_document`, without `documents:read` or
  `documents:write`. Official structured document plugins (`org.refmd.canvas`
  and `org.refmd.bases`) keep their live collaborative graph/view definitions
  in `type_document` CRDT containers via `data.patch` (including `text_splice`
  on Canvas card text) while maintaining a synchronized Markdown mirror for
  **Open as Markdown** and Git synchronization. The client asks for the view
  again when the document changes, as when another device or member changed its
  data.
- A document of a plugin-defined type opens in one pane: where documents
  open as a split view, it opens without one.
- Without the plugin, or with it turned off, the tab says which plugin and
  type the document needs, and that the plugin is installed and turned on in
  Plugins.
- The document's text, which a plugin may keep its content in, stays the
  user's: Open as Markdown in the document menu, and on the screen that says
  the plugin is needed, shows and edits it as a Markdown document, and Open
  as followed by the type's name shows the plugin's view again.

### 6.12 Previews

```
"previews": [{ "id": "slides", "title": "Slides", "when": { "front_matter": { "slides": true } } }]
```

A preview shows a Markdown document in another form beside its text, as
slides, a mind map, or a printed page. For a Markdown document that matches
`when`, by keys and values of its front matter or by `tag`, the plugin's view
takes the place of the client's rendering: on the right of a split view,
whose left side is the plain Markdown editor, and in the view mode. The
document menu switches between the plugin's preview and the client's; the
document stays Markdown, which clients without the plugin show as usual.
With `opens` `true`, a matching document opens in its preview, as a board
kept in a Markdown list, and Open as Markdown shows its text.

The client asks for the preview with `view.open`, `place` `preview`, the
document, its `text`, and the `selection`. As the user types, it sends
`view.text` with the new text and selection, at most every 50 ms, and only
the latest when the plugin is busy; when only the caret moves, it sends the
selection alone. The plugin answers with updates, such as the slide that
changed and `scroll` to the slide being written, so that the preview follows
the text as it is typed (requirement 2.3). A preview's requests give the
plugin the document, which it may read and change, as a board moves its
cards in the list.

### 6.13 Status bar items

```
"status_bar": [{ "id": "words", "title": "Words", "follows": "selection" }]
```

A status bar item is a small view in the status bar, with `place` `status`,
as a count of the words selected. With `follows` `selection`, it receives
`view.text` for the active document as a preview does; otherwise it changes
with `view.update`. Clicking it sends a `click` event with `target` its `id`.

### 6.14 Document headers

```
"headers": [{ "id": "banner", "when": { "front_matter": { "banner": "*" } } }]
```

A header is a view above a Markdown document, under the pane's header, in
every mode, as a banner image, the document's place among others, or a
toolbar of its own. It is shown for documents that match `when`, as for
previews, where `"*"` matches any value, or for every document without it,
and its requests give the plugin the document.

### 6.15 File tree and tabs

```
"file_tree": { "decorations": true, "folders": true }
```

- **Decorations.** The client sends `tree.decorate` with the documents and
  folders the file tree shows and the documents of the tabs, and asks again
  when they change. Item IDs passed to `tree.decorate` are data-only (plugins
  may read their plugin data via `data.get`, not their text via `document.get`
  without `documents:read`). The plugin answers `items`, each `{"item"}` with
  optionally `icon` (section 4), `color`, a color of the theme (`accent`,
  `success`, `warning`, `danger`, `muted`) or a hexadecimal color, measured
  as themes' colors are, `badge`, a short text such as a count, and
  `hidden`, which leaves the item out of the tree. The tree and the tabs draw
  them beside the item's title.
- **Folders.** With `folders`, a click on a folder's title sends `event` with
  `folder.opened` and the folder, so that the plugin may open a document for
  it with `workspace.open`, as a note that stands for its folder; the folder
  opens and closes as usual.

### 6.16 Settings

```
"settings": true
```

When the plugin is enabled, its settings view is mounted directly as a page in
**Settings** (for personal plugins) or **Workspace settings** (for workspace
shared plugins), and its row in Plugins also links straight to that page. The
client calls `view.open` with `place` `settings` and `view` `settings`. The
plugin keeps its settings on the device with `settings.set`; `plugin.activate`
gives them to each new instance.

### 6.17 Events

```
"events": ["document.opened", "document.saved", "document.created", "documents.changed",
           "workspace.opened"]
```

The client tells a plugin that declares them what happens, with `event`:

- `document.opened`: another document became the active one, in the
  focused tab;
- `document.saved`: the active document was saved;
- `document.created`: the user created a document on this device; the
  plugin may fill it, with `documents:write`, before the user types in it,
  as from a template;
- `documents.changed`: documents changed, on this device or another, in the
  workspaces the plugin may read, or documents of its own types in the
  workspace shown; `changes` lists
  them as `{"document", "change"}`, where `change` is `created`, `edited`,
  `renamed`, `moved`, `deleted`, or `restored`, at most once a second for a
  burst of changes;
- `workspace.opened`: the workbench showed a workspace, when it opened or
  when the user chose another; the plugin may open a document, as a home
  page;
- `folder.opened`: section 6.15.

The request gives the plugin the workspace shown, and the document the
event is about, which it may keep plugin data in. Reading or editing the
document's text requires `documents:read` or `documents:write` on that
workspace unless the document is of one of the plugin's own types. The plugin
answers `null`; what it changes is sent, and it opens nothing, except in
`workspace.opened` and `folder.opened` (section 2.4).

### 6.18 Full screen

`workspace.open` with `place` `fullscreen` shows a view of the plugin's own,
a document of its type, or a preview over the whole window, as slides being
presented; Escape returns to the window. Third-party full-screen views always
show a host-owned attribution bar identifying the plugin with an exit control.
Keys reach the view through `data-keys` (section 5.4), as the arrow keys that
move between slides.

### 6.19 Attachment viewers

```
"viewers": [{ "id": "pdf", "title": "PDF", "types": ["application/pdf"] }]
```

A viewer shows attachments of the media types it lists, as the pages of a
PDF file. Opening such an attachment, from a link to it or from the
document's attachments, shows it in a tab with the view the plugin returns
for `view.open` with `view`, the viewer's identifier, `place` `attachment`,
`attachment`, and `document`, the document it is attached to; the view's
requests give the plugin both, so that it reads the attachment with
`attachment.get` without `documents:read`. The attachment's menu still
offers to save it or open it in another application.

## 7. Limits

| Resource | Limit | Desktop | Web |
| --- | --- | --- | --- |
| Memory | 256 MiB per instance | Store limits in Wasmtime | Module memory maximum clamped to 256 MiB and enforced by the browser |
| CPU & wall-clock time | 2 s CPU per request (including exports); 10 s CPU per `task.run`; 5 s `_initialize()` (desktop); 60 s wall-clock deadline per request | Epoch interruption + wall-clock deadline in Wasmtime | Worker termination timer (paused during host calls) + 60 s wall-clock deadline |
| Key handling | 100 ms per `editor.key`, after which the editor acts on the key as usual | Measured by the client | Measured by the client |
| RPC & bulk payloads | 8 MiB view messages; 96 MiB bulk messages (`process.export`/`import`, `attachment.create`, `network.fetch`, `network.stream`, `document.create`/`edit`, `data.set`, `data.patch`); 128 MiB cumulative host-call payload per request | Checked by the dispatcher | Checked by the dispatcher |
| Network & streaming | `network.fetch`: 64 MiB request/response body, 30 s per-fetch timeout (clamped to 60 s request wall-clock deadline), ≤ 5 same-origin redirects; `network.stream`: ≤ 4 concurrent streams/plugin, 1 MiB/item, 64 MiB/stream, 30 s header / 60 s idle / 300 s lifetime | Enforced by native HTTP client & host runtime | Enforced by Worker/Companion bridge & host runtime |
| Plugin data, comments & media | `data.set`/`data.patch`: 64 KiB on `document`, 8 MiB on `type_document`/`workspace`, ≤ 1,000 ops/patch, nesting depth ≤ 32; `comments.create`: ≤ 16 KiB UTF-8 text; `<refmd-audio>`: ≤ 64 MiB bound-document attachment in memory | Checked by the engine & client | Checked by the engine & client |
| View timers & presence | `view.timer`: ≤ 16 active timers/view (`16..=3,600,000` ms one-shot, `50..=3,600,000` ms repeat); `view.presence`: ≤ 4 KiB JSON state, 10 Hz outbound throttle, 30 s peer TTL | Enforced by the client | Enforced by the client |
| Renderer SVG | 4 MiB of SVG; 5,000 SVG elements; nesting depth 64; 20,000 `<use>` expansions | Checked by the sanitizer | Checked by the sanitizer |
| View answers | 8 MiB of data/output; 50,000 elements (2,000 per `refmd-list` row); 8 actions (title ≤ 120 chars, action label ≤ 64 chars); 256 updates per call; 64 queued updates | Checked by the client | Checked by the client |
| Templates | 250,000 steps per filling, 32 levels of includes/macros/nesting, 100,000 items per collection | Checked by the client | Checked by the client |
| Host calls & notifications | 10,000 host calls and 5 notifications per request | Counted by the dispatcher | Counted by the dispatcher |

## 8. Installation

- **Preinstalled plugins** are bundled with the clients and run under the exact
  same runtime, capability, and security rules as third-party plugins:
  - Personal-scope defaults: `org.refmd.mermaid` (Mermaid diagram renderer),
    `org.refmd.math` (LaTeX math renderer), `org.refmd.pdf` (in-app PDF
    attachment viewer), `org.refmd.converter` (document import/export).
  - Workspace-scope defaults (enabled): `org.refmd.slides` (Markdown slide deck
    preview), `org.refmd.journal` (timestamped micro-journal timeline;
    see `plugins/journal/README.md`), `org.refmd.bases` (Table/Cards/Kanban
    database views over front matter and tags), `org.refmd.canvas` (infinite
    whiteboard built on standard SVG, positioned cards, and pointer events).
  Separately, the client ships 14 toggleable built-in **Features** (backlinks,
  outgoing links, outline, hover page preview, front-matter properties,
  bookmarks, daily notes, temporary notes, note composer, slash commands,
  templates, workspace presets, Neovim mode, and Git repository
  synchronization; [Git](../guides/git-sync.md)) in **Settings → Features**. The
  desktop client embeds the modules built in `plugins/` (`cargo build --release
  --target wasm32-wasip1`) when present at build time, or loads them at run
  time from `REFMD_PLUGIN_DIR`.
- **Other plugins** are installed from a file or an HTTPS URL (or loopback
  `http://localhost` / `127.0.0.1` / `[::1]` during development). Before
  installing, the client shows the plugin's name, publisher, version,
  description, requested capabilities, and SHA-384 module hash, granting
  nothing until the user approves.
- **Updates** of URL-installed plugins are checked from their recorded source
  URL and applied only with user confirmation; newly requested capabilities
  require re-approval. (`crates/plugins/src/catalog.rs` additionally provides
  ECDSA P-384 signed catalog verification and SemVer update checks for
  catalog-distributed plugins.)
- **Identity.** A module continues an installed plugin (keeping its grants,
  settings, and secrets) only if fetched from the same recorded source URL. A
  module from a file or another URL claiming an installed plugin's `id` is
  treated as a replacement that starts with no grants, settings, or secrets.
  Official plugin identifiers cannot be claimed.
- **Uninstalling** deletes the plugin's module and device secrets (unless the
  user chooses to keep secrets); workspace plugin data remains.
- **Workspace shared plugins.** A member holding `manage_workspace` can enable
  or disable workspace-scoped plugins and record their source URL and SHA-384
  module hash in the workspace's encrypted plugin data
  (`org.refmd.workspace.plugins`, synchronized to all members). Members are
  offered to install missing shared plugins as their own installations; any
  module whose hash differs from the recorded SHA-384 is refused.
- **Trust.** Installing a plugin is the user's decision to trust its publisher:
  views render inside the client window ([Threat Model](../architecture/security/threat-model.md),
  N20), and actions taken with granted capabilities are the plugin's own (N13).

Installed modules, grants, and settings are device-local
([Local Storage](../architecture/local-storage.md), section 4).

Both desktop and web hosts share the same engine host-function implementation
(`refmd_engine::plugin_host`) and capability dispatcher:

- **Desktop:** Each enabled plugin runs on its own thread with Wasmtime (plus
  compiled-module caching across restarts). Identifiers use `{workspace}` and
  `{workspace}.{resource}` in base64url; credentials live in the device's
  encrypted store.
- **Web:** Each enabled plugin runs in a dedicated Web Worker, blocking on a
  `SharedArrayBuffer` for page/engine host calls (requiring cross-origin
  isolation). The worker and page coordinate `time.now`, `time.offset`,
  `network.fetch`, and `network.stream` (first checking
  `Permission::PersonalPlugins` via `network.check`, sending no cookies, never
  using RefMD's Git relay, and refusing RefMD's own origin and cross-alias
  loopback ports). When the optional **RefMD Companion** browser extension
  (`extension/`) is active on the current origin, validated `network.fetch` and
  `network.stream` calls are bridged via `window.postMessage` to the
  extension's background service worker so plugins can reach non-CORS HTTPS and
  explicit-port loopback HTTP (`127.0.0.1:<port>`, `localhost:<port>`) APIs
  directly from the user's browser; otherwise the client falls back to
  browser-direct CORS `XmlHttpRequest` / `fetch` `ReadableStream` (note:
  Chromium MV3 `<all_urls>` does not match bracketed IPv6 `http://[::1]:*`, so
  `[::1]` uses direct browser `fetch` and requires CORS headers, making
  `127.0.0.1` or `localhost` preferable for local tools without CORS). Official
  plugins are published at `/plugins/web/{prefix}.wasm`, fetched on demand,
  verified against their full SHA-384 hash, and cached by the browser/service
  worker.

## 9. Development

### 9.1 Reports

A plugin's card in **Settings → Plugins** shows its diagnostic report: failed
templates (with line numbers), dropped HTML elements/attributes, unsupported
CSS selectors/properties/values, element/list cap warnings, and unknown
`view.update` targets.

### 9.2 Reinstalling during development

Reinstalling a local `.wasm` file via **Install → From file** replaces the
module while keeping the developer workflow in place; URL-installed plugins
also offer **Check for update** in their card.

### 9.3 SDKs

`refmd-sdk` (Rust) provides `manifest!`, `templates!`, `locales!`,
`style!`, `plugin!`, and typed `host::*` wrappers. SDKs for Go, TypeScript,
AssemblyScript, Zig, C/C++, and MoonBit live under `sdk/` (see `sdk/README.md`
and scaffold starters with `refmd plugin init`).

## 10. Scope Boundaries

Plugins cannot break confinement ([Threat Model](../architecture/security/threat-model.md), C10):
they cannot spawn local processes, open listening sockets (use `refmd` CLI /
`refmd mcp` instead), embed external web pages, or register custom URL schemes.
End-to-end encrypted synchronization and backup belong to the client, and
appearance customization belongs to [Themes](themes.md).

In the web client without the companion extension, `network.fetch` reaches only
servers that permit the client's origin via CORS; installing the **RefMD
Companion** browser extension (`extension/`, zero-knowledge direct browser
`fetch` with cookies omitted) or using the desktop client enables non-CORS
HTTPS APIs. Background tasks run only while the workbench tab is open. Built-in
Git synchronization is unaffected because it uses RefMD's native transport and
zero-knowledge relay ([Git](../guides/git-sync.md)).

## 11. Rationale

- **Core Wasm modules + JSON RPC:** A single message entry point runs
  identically on Wasmtime and browser WebAssembly without Component Model
  translation steps, and every language ships a JSON library.
- **Declarative templates & scoped CSS drawn by the client:** Keeping plugin
  code out of the UI thread prevents access to decrypted memory/keys, preserves
  native IME/focus/keyboard/accessibility handling, auto-escapes untrusted
  document text, and makes views themeable.
- **Targeted `view.update` patches:** Patching elements by `id` avoids full-view
  re-renders and preserves input focus on large views.
