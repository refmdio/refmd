# Plugins

This document specifies how plugins extend RefMD clients: the module format,
the interface between a plugin and the client, the capabilities a user grants,
what plugins can contribute, and how they are installed. The requirements are
F-EXT-1 to F-EXT-6 in [Requirements](requirements.md), and the confinement claim
is C10 in the [threat model](security/threat-model.md).

## 1. Module

A plugin is one WebAssembly module, which runs unchanged on every platform:

- It is a core module that uses the WebAssembly 2.0 instruction set, built for
  `wasm32-unknown-unknown`. It imports nothing but the host functions of
  section 2, and in particular no WASI interfaces.
- Its manifest (section 4) is a UTF-8 JSON document in a custom section named
  `refmd-plugin`.
- The module is at most 32 MiB.

The client identifies an installed module by its SHA-384 hash.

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
  allocated by `refmd_alloc`, and reads the response.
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

### 2.3 Client requests

The client sends these requests to `refmd_handle`. A plugin answers the ones
its manifest declares and `plugin.activate`, and replies `not_found` to others.

| Method | Parameters | Result |
| --- | --- | --- |
| `plugin.activate` | `capabilities`, the granted capabilities; `settings`, the user's settings for the plugin; `language`, the interface language tag | `null` |
| `command.run` | `command`; `workspace`, `document`, and `selection` (`{"start", "end"}` in UTF-8 bytes), when there are active ones | `null`, or a view to show in a dialog |
| `render` | `language`, `source`, `theme` (`light` or `dark`), and `width` in pixels | `{"svg"}` |
| `editor.decorate` | `document`, `text` | `{"decorations": [{"start", "end", "style"}]}`, where `style` is `emphasis`, `muted`, `highlight`, `info`, `warning`, or `error` |
| `view.open` | `view`, the identifier of a pane or document type; `document`, for a document of a plugin-defined type | A view |
| `view.event` | `view`, `control`, and `value` | The updated view |
| `process.convert` | `processor`, `document`, `text` | `{"text"}` |
| `process.import` | `processor`, `name`, `content` (base64) | `{"documents": [{"path", "text"}]}` |
| `process.export` | `processor`, `document`, `title`, `text` | `{"name", "content"}` (base64) |
| `task.run` | `task` | `null` |

Workspaces and documents are named by opaque strings that the client assigns
and keeps stable.

### 2.4 Host functions

A plugin calls these through `call`. The client checks each against the
plugin's capabilities (section 3) before performing it.

| Method | Parameters | Result | Capability |
| --- | --- | --- | --- |
| `documents.list` | `workspace`, optional | `[{"workspace", "document", "path", "title", "type"}]`, where `path` is the folder titles and title joined by `/` | `documents:read` |
| `document.get` | `document` | `{"workspace", "document", "title", "type", "text"}` | `documents:read`, or the document is given in the request |
| `document.create` | `workspace`, `parent` (optional), `title`, `type` (optional), `text` (optional) | `{"document"}` | `documents:write` |
| `document.edit` | `document`, and either `text` (the whole new text) or `start`, `end`, and `insert` | `null` | `documents:write` |
| `data.get` | `place`: `{"document"}`, `{"workspace"}`, or `{"type_document"}` (section 5.6) | The stored JSON value, or `null` | None |
| `data.set` | `place`, `value` | `null` | None, beyond permission to edit the resource |
| `network.fetch` | `url` (HTTPS), `method`, `headers`, `body` (base64, optional) | `{"status", "headers", "body"}` (base64); redirects to other origins are not followed | `network:{origin}` of the URL |
| `credentials.get` | `name` | The stored string, or `null` | `credentials` |
| `credentials.set` | `name`, `value` (a string, or `null` to delete) | `null` | `credentials` |
| `notify` | `title`, `body` | `null` | `notifications` |

### 2.5 Lifecycle

The client starts one instance of each enabled plugin when it is first needed,
and sends `plugin.activate` with the plugin's granted capabilities and the
user's settings for it. An instance that traps or exceeds a limit (section 6)
is discarded, and a new instance is started for the next request.

## 3. Capabilities

Nothing is granted by default. A user grants capabilities to a plugin on each of
the user's devices, and the client checks them in every host function, once,
in the engine, independently of the WebAssembly engine.

| Capability | Allows |
| --- | --- |
| `documents:read` | Reading the documents of the workspaces the user chooses for the plugin |
| `documents:write` | Changing those documents, within the user's own permissions |
| `network:{origin}` | HTTPS requests to one origin, such as `https://api.github.com` |
| `credentials` | Storing and reading the plugin's own secrets on the device |
| `notifications` | Showing notifications |

A plugin always has access to its own plugin data (section 5.6) and to the
documents and selections it is given in a request, such as the source of a code
block it renders. A plugin never receives private keys or symmetric keys.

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
  "capabilities": ["documents:read", "documents:write"],
  "contributes": { ... }
}
```

`id` is a reverse domain name, `version` follows Semantic Versioning, and
`capabilities` lists the capabilities the plugin may ask for. `contributes`
declares the contributions of section 5. Text shown to users may be given as an
object keyed by language tag, such as `{"en": "Board", "ja": "ボード"}`.

## 5. Contributions

### 5.1 Commands

```
"commands": [{ "id": "kanban.new-board", "title": "New board", "keybinding": "ctrl-shift-b" }]
```

Commands appear in the command palette and can be bound to keys. The client
sends `command.run` with the command and the active document and selection.

### 5.2 Renderers

```
"renderers": [{ "language": "mermaid" }]
```

A renderer turns a fenced code block of a language into an image. The client
sends `render` with the source, the theme, and the available width, and the
plugin returns SVG. The client removes scripts, event handler attributes,
`foreignObject` elements, and references to anything outside the image, and
draws the result. Rendering is cached by source, theme, and width.

### 5.3 Document types

```
"document_types": [{ "id": "board", "name": "Board", "extension": "board" }]
```

A document of a plugin-defined type opens in the plugin's view (section 5.8).
Its collaborative state holds the plugin's data. Clients without the plugin show
which plugin the document needs (F-EXT-6).

### 5.4 Editor extensions

```
"editor": { "panes": [{ "id": "outline", "title": "Outline" }], "decorations": true, "insertions": true }
```

A pane is a view shown beside the editor. Decorations are ranges of the active
document with a style from a fixed set, which the plugin returns for
`editor.decorate`. Insertions are text inserted at the cursor through
`documents:write`.

### 5.5 Document processing

```
"processing": [{ "id": "format", "title": "Format document" },
               { "id": "import-opml", "kind": "import", "extensions": ["opml"] },
               { "id": "export-pdf", "kind": "export", "extension": "pdf" }]
```

Conversions receive a document and return a new text. Import formats receive
file contents and return Markdown documents; export formats receive a document
and return file contents, which the user saves. Export produces plaintext
outside the client, as for built-in export.

### 5.6 Plugin data

A plugin stores data in the three places of the key hierarchy, section 6.8:

- data attached to a document, in the document's collaborative state under the
  plugin's identifier;
- the collaborative state of documents of its own types;
- a plugin data resource of each workspace, shared by the workspace's members.

The host functions `data.get` and `data.set` (section 2.4) read and change a
JSON value in these places. Changes are encrypted, signed, and synchronized like documents,
and require the permissions for editing the resource that holds them.

### 5.7 Background tasks

```
"tasks": [{ "id": "sync", "interval_minutes": 15 }]
```

While the client runs, it sends `task.run` at the declared interval, which is at
least one minute, within the limits of section 6.

### 5.8 Views

Panes, documents of plugin-defined types, and dialogs are views. A plugin
returns a view as a tree of components that the client renders with its own
user interface components:

| Component | Content |
| --- | --- |
| `column`, `row` | Children, with spacing from a fixed scale |
| `heading`, `text` | Text, with emphasis from a fixed set |
| `markdown` | Markdown rendered by the client |
| `image` | SVG, sanitized as for renderers |
| `button`, `checkbox`, `input`, `select` | A control with an identifier and a label |
| `list`, `table` | Rows of components |
| `divider` | — |

User actions on controls are sent to the plugin as `view.event` with the
control's identifier and value, and the plugin returns the updated view. Plugins
do not draw, run scripts, or style the client, so views follow the client's
theme, keyboard operation, and accessibility.

## 6. Limits

| Resource | Limit | Desktop | Web |
| --- | --- | --- | --- |
| Memory | 256 MiB per instance | Store limits in Wasmtime | An imported memory with a maximum size |
| CPU time | 2 s per request, 10 s per background task | Epoch interruption in Wasmtime | Termination of the plugin's worker |
| Renderer output | 4 MiB of SVG | Checked by the client | Checked by the client |
| Host calls | 10,000 per request | Counted by the client | Counted by the client |

## 7. Installation

- **Official plugins** are bundled with the clients, installed and enabled by
  default where the requirements say so, such as the Mermaid and mathematics
  renderers (F-EDIT-6), and updated with the client. The desktop client
  embeds the modules built in `plugins/` (`cargo build --release --target
  wasm32-unknown-unknown`) when they exist at build time. Otherwise, and
  when `REFMD_PLUGIN_DIR` names a directory, it reads them at run time. A
  missing renderer leaves its blocks unrendered, and the preview says how to
  build it; the client never stops working for lack of one.
- **Other plugins** are installed from a file or an HTTPS URL. Before
  installing, the client shows the plugin's name, publisher, version,
  description, requested capabilities, and module hash, and grants nothing
  until the user grants it.
- **Updates** of a plugin installed from a URL are offered by the client and
  applied only with the user's confirmation. An update that asks for more
  capabilities is not granted them until the user grants them again.
- **Recommended plugins.** A member holding `manage_workspace` can list
  recommended plugins in the workspace settings, each with its identifier,
  source URL, and module hash. Members are offered to install them, as
  installations of their own.

Installed modules, their grants, and their settings are device settings
(storage, section 4).

## 8. Rationale

**Core modules.** The WebAssembly component model is not supported by
browsers, and its toolchains add a translation step for the web client. A
single message entry point in a core module runs unchanged on both engines.

**JSON messages.** Plugins are written by third parties in many languages, and
every language has a JSON library. Messages are small compared with the
document text they carry, which plugins receive only when they need it.

**Views as descriptions.** Rendering plugin views with the client's own
components keeps them consistent with the rest of the client, operable from
the keyboard, and accessible, and gives plugins no way to imitate the client's
own prompts.
