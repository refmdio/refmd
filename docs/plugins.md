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
| `command.run` | `command`; `workspace`, the workspace shown; `document` and `selection` (`{"start", "end"}` in UTF-8 bytes), the active ones, or `document`, or `folder`, the one of the file tree the command was chosen for | `null`, or a view to show in a dialog |
| `render` | `language`, `source`, `theme` (section 5.8), and `width` in pixels | `{"svg"}` |
| `editor.decorate` | `document`, `text` | `{"decorations": [{"start", "end", "style"}]}`, where `style` is `emphasis`, `muted`, `highlight`, `info`, `warning`, or `error` |
| `view.open` | `view`, the identifier of a pane, a document type, or a view of the plugin's own; `document`, for a document of a plugin-defined type; `workspace`, the workspace shown, for a view of the plugin's own | A view |
| `view.event` | `view`, `control`, and `value`; `document`, for a view of a document or a pane beside one | The updated view |
| `process.convert` | `processor`, `document`, `text` | `{"text"}` |
| `process.import` | `processor`, `name`, `content` (base64) | `{"documents": [{"path", "text"}]}` |
| `process.export` | `processor`, `document`, `title`, `text` | `{"name", "content"}` (base64) |
| `task.run` | `task` | `null` |
| `event` | `event` (section 5.9), `workspace`, and `document`, for an event about one | `null` |

Workspaces and documents are named by opaque strings that the client assigns
and keeps stable.

### 2.4 Host functions

A plugin calls these through `call`. The client checks each against the
plugin's capabilities (section 3) before performing it. A client that does not
provide a function answers `not_found`.

| Method | Parameters | Result | Capability |
| --- | --- | --- | --- |
| `documents.list` | `workspace`, optional | `[{"workspace", "document", "parent", "path", "title", "type"}]`, where `parent` is the identifier of the document's folder, or `null` at the top of the workspace, and `path` is the folder titles and title joined by `/` | `documents:read`; without it, the documents of the plugin's own types in the workspace given in the request |
| `folders.list` | `workspace`, optional | `[{"workspace", "folder", "parent", "path", "title"}]`, with `parent` and `path` as for documents | `documents:read` |
| `document.get` | `document` | `{"workspace", "document", "title", "type", "text"}` | `documents:read`, or the document is given in the request, or is of one of the plugin's types in the workspace given |
| `document.create` | `workspace`, `parent` (a folder identifier, optional), `title`, `type` (optional), `text` (optional) | `{"document"}` | `documents:write`; without it, a document of one of the plugin's types at the top of the workspace given in the request |
| `workspace.open` | `document`, or `view`, the identifier of a view of the plugin's own (section 5.8); `place`, optional: `tab` (the focused tab, the default), `new_tab`, `right` (a pane to the right), or `sidebar` (the right sidebar, for a view) | `null`; the client shows it once the request is answered | A document the plugin may read; only in answer to the user, in `command.run` or `view.event` |
| `folder.create` | `workspace`, `parent` (optional), `title` | `{"folder"}` | `documents:write` |
| `document.edit` | `document`, and either `text` (the whole new text) or `start`, `end` (UTF-8 byte offsets), and `insert` | `null` | `documents:write`, or the document is of one of the plugin's types and given in the request |
| `data.get` | `place`: `{"document"}`, `{"workspace"}`, or `{"type_document"}` (section 5.6) | The stored JSON value, or `null` | None, for a workspace the user chose for the plugin, a document in one, or a document given in the request |
| `data.set` | `place`, `value` | `null` | As for `data.get`, and permission to edit the resource |
| `network.fetch` | See section 2.5 | See section 2.5 | `network:{origin}` of the URL |
| `credentials.get` | `name` | The stored string, or `null` | `credentials` |
| `credentials.set` | `name`, `value` (a string, or `null` to delete) | `null` | `credentials` |
| `notify` | `title`, `body` | `null` | `notifications` |
| `time.now` | None | The current time in milliseconds since 1970-01-01T00:00:00Z | None |
| `time.offset` | None | The offset of the device's local time from UTC now, in minutes east of UTC, such as `540` in Japan | None |

### 2.5 Network requests

`network.fetch` performs one HTTPS request:

| Parameter | Content |
| --- | --- |
| `url` | An absolute `https://` URL without user information |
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
`headers`. It follows redirects to the same origin, and returns a redirect to
another origin as its response. Request and response bodies are limited to
64 MiB each. A failure to connect is the error `failed`, as is a server that
does not answer within 30 seconds.

In the web client, the browser follows every redirect itself before the
client sees it. When a request ends on another origin, that request was made,
without cookies and only if the other server allows it by CORS, but its
answer is withheld: the plugin receives status 302 with the final address as
`location`, and follows it only with a grant for that origin.

### 2.6 Lifecycle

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
| `network:{origin}` | HTTPS requests to one origin, such as `https://api.github.com`; an origin is `https://` followed by a host name and an optional port |
| `credentials` | Storing and reading the plugin's own secrets on the device |
| `notifications` | Showing notifications |

A plugin always has access to its own plugin data (section 5.6), to the
current time and the local time zone's offset, and to the documents and
selections it is given in a request, such as the source of a code block it
renders; it also changes the text of a document of one of its own types it
is given, as its view does (section 5.3). A view of its own (section 5.8)
is given the workspace shown, in which the plugin lists, creates, reads,
and changes the documents of its own types, and no others. A plugin never
receives private keys or symmetric keys.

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
  "capabilities": ["documents:read", "documents:write"],
  "contributes": { ... }
}
```

`id` is a reverse domain name, `version` follows Semantic Versioning, and
`capabilities` lists the capabilities the plugin may ask for, where
`network:user` stands for origins the user chooses (section 3). `contributes`
declares the contributions of section 5. `style`, optional, is a stylesheet
for the plugin's views ([Themes](themes.md), section 10). Text shown to users
may be given as an object keyed by language tag, such as
`{"en": "Board", "ja": "ボード"}`.

A contribution with an icon, such as a document type, a view, or a command
in the ribbon, gives it as `icon`: the name of one the clients carry,
`notebook-pen`, `calendar`, `kanban`, `list-todo`, `file-text`, `clock`,
`tags`, `link`, `message-square`, or `list-tree`; or the plugin's own SVG
markup, at most 32 KiB, which the client sanitizes as it does renderers'
images (section 5.2) and draws in the color of the text around it, as its
own icons, so that it follows the theme. Anything else is drawn as a
puzzle piece.

## 5. Contributions

### 5.1 Commands

```
"commands": [{ "id": "kanban.new-board", "title": "New board", "keybinding": "ctrl-shift-b",
               "icon": "kanban", "ribbon": true, "menus": ["folder", "editor"] }]
```

Commands appear in the command palette and can be bound to keys. The client
sends `command.run` with the command and the active document and selection,
which the request gives the plugin, and the workspace shown, in which it may
use the documents of its own types (section 3). A command may also be:

- in the ribbon, with `ribbon`, as a button of its `icon` (section 4);
- in `menus`: `file` and `folder`, the file tree's menus of a document and
  of a folder, where it runs on the row's document or folder, which the
  request gives the plugin; `document`, the document menu of a pane; and
  `editor`, the plain Markdown editor's menu, both on the active document
  and selection.

### 5.2 Renderers

```
"renderers": [{ "language": "mermaid" }]
```

A renderer turns a fenced code block of a language into an image. The client
sends `render` with the source, the theme, and the available width, and the
plugin returns SVG. The client removes scripts, event handler attributes,
`foreignObject` elements, and references to anything outside the image,
whatever namespace prefix an attribute carries; it keeps embedded PNG, JPEG,
GIF, and WebP images only when their header shows a bounded size, and scales
an image larger than 4096 pixels in either direction down to fit. It then
draws the result. Rendering is cached by source, theme, and width.

### 5.3 Document types

```
"document_types": [{ "id": "board", "name": "Board", "extension": "board" }]
```

A document of a plugin-defined type opens in the plugin's view (section 5.8).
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
  `view.open` with `view`, the type's identifier, and `document`. The view's
  requests give the plugin the document, which it may read and edit, and
  whose state it keeps with `data.get` and `data.set` and the place
  `type_document`, without `documents:read` or `documents:write`. The
  client asks for the view again when the document changes, as when another
  device or member changed its data.
- Without the plugin, or with it turned off, the tab says which plugin and
  type the document needs, and that the plugin is installed and turned on in
  Plugins.
- The document's text, which a plugin may keep its content in as the
  journal does, stays the user's: Open as Markdown in the document menu,
  and on the screen that says the plugin is needed, shows and edits it as
  a Markdown document, and Open as followed by the type's name shows the
  plugin's view again.

### 5.4 Editor extensions

```
"editor": { "panes": [{ "id": "outline", "title": "Outline" }], "decorations": true, "insertions": true }
```

A pane is a view shown beside the editor. Decorations are ranges of the active
document with a style from a fixed set, which the plugin returns for
`editor.decorate`. Insertions are text inserted at the cursor through
`documents:write`.

- **Panes.** The command palette offers Show and Hide followed by the pane's
  title. A shown pane is beside the focused tab's document, with the view the
  plugin returns for `view.open` with `view`, the pane's identifier, and
  `document`, the active document, which its requests give the plugin. The
  client asks for the view again when another document becomes active and
  after the active document is saved.
- **Decorations.** The client asks each plugin that declares `decorations`
  when a document becomes active and after it is saved. It keeps at most
  10,000 decorations from each plugin, and leaves out ranges that are empty,
  outside the text, or not at character boundaries, and unknown styles. It
  draws them over the Markdown source and over the block being edited in
  rendered editing, in its own colors: `emphasis` in a heavier weight,
  `muted` in the muted text color, `highlight` with a highlighted background,
  and `info`, `warning`, and `error` underlined, the last two with a wavy
  line. Decorations follow the user's edits until the next answer replaces
  them, and change nothing else: not the text, its layout, or selection.
- **Insertions.** A command receives the active document and the selection.
  The plugin inserts text with `document.edit` and `start`, `end`, and
  `insert`, which needs `documents:write` for the document's workspace. When
  the plugin declares `insertions` and the document was given in the
  request, the client shows the new text and puts the caret after the
  inserted text.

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

- `kind` is `convert` (the default), `import` with `extensions`, or `export`
  with `extension`; extensions are letters and digits without the dot. A
  processor without `title` is named after its format, such as Export as
  PDF…. The command palette offers every processor; the document menu offers
  conversions and export formats for a Markdown document, and the client's
  import and export offer the formats beside its own.
- A conversion's request gives the plugin the document. The client saves the
  document first and replaces its text with the returned `text` as one edit,
  which others receive as a change.
- An import's `path` is folder titles and the document's title joined by `/`,
  without empty, `.`, or `..` parts. The client creates the documents and
  their folders in the folder shown, or at the top of the workspace, and
  refuses an answer of more than 10,000 documents or 64 MiB of text.
- An export's `name` is a file name without `/`, `\`, or `:`; the client
  names the file `export` otherwise, adds the format's extension if the name
  lacks it, and refuses a file of more than 64 MiB. It saves the file where
  the user chooses.

### 5.6 Plugin data

A plugin stores data in the three places of the key hierarchy, section 6.8:

- data attached to a document, in the document's collaborative state under the
  plugin's identifier;
- the collaborative state of documents of its own types;
- a plugin data resource of each workspace, shared by the workspace's members.

The host functions `data.get` and `data.set` (section 2.4) read and change a
JSON value in these places. Changes are encrypted, signed, and synchronized like documents,
and require the permissions for editing the resource that holds them.

The place `type_document` names a document of one of the plugin's own types
(section 5.3); `document` names any document.

A plugin reaches plugin data only in the workspaces the user chose for it
(section 3), or in a document given in the request. Otherwise a plugin
allowed to read one workspace could copy its text into the plugin data of
another workspace, where that workspace's members would receive it.

### 5.7 Background tasks

```
"tasks": [{ "id": "sync", "interval_minutes": 15 }]
```

While a workbench of either client is open, the client sends `task.run` to
each enabled plugin at the interval its task declares, which is at least one
minute, within the limits of section 6: a task first runs one interval after
the workbench opens or the plugin is turned on, and runs again one interval
after its last run started. The client looks for due tasks each minute and
runs them one after another, so that runs of one task never overlap. A task
that fails is tried again at its next interval.

### 5.8 Views

```
"views": [{ "id": "timeline", "title": "Timeline", "icon": "clock", "place": "sidebar" }]
```

A plugin may have views of its own, not of a document, such as a timeline
of all its documents. Open followed by the view's title in the command
palette opens one in a tab, or, with `place` `sidebar`, in the right
sidebar, whose header has a button for it with its `icon` (section 4);
`workspace.open` opens one in either. The client asks for the view with
`view.open` and `view`, the view's identifier, and `workspace`, the
workspace shown, which its requests give the plugin (section 3), and asks
again when another workspace is shown. A tab of a view whose plugin is
missing says which plugin it needs.

Panes, documents of plugin-defined types, views of a plugin's own, and
dialogs are views. A plugin
returns a view as a tree of components that the client renders with its own
user interface components. Each component is a JSON object with a `type`:

| `type` | Fields |
| --- | --- |
| `column`, `row` | `children`, an array of components; `spacing`, optional: `small`, `medium` (default), or `large` |
| `heading` | `text` |
| `text` | `text`; `emphasis`, optional: `strong`, `muted`, `warning`, or `error` |
| `markdown` | `text`, Markdown rendered by the client |
| `image` | `svg`, sanitized as for renderers; `label`, the text alternative |
| `button` | `id`, `label`; `primary`, optional, a boolean |
| `checkbox` | `id`, `label`, `checked` |
| `input` | `id`, `label`, `value`; `placeholder`, optional; `secret`, optional, a boolean for fields whose value is hidden as it is typed and never shown again; `multiline`, optional, a boolean, with `rows`, optional, its height in lines, 1 to 20, 4 by default; `label_hidden`, optional, a boolean for a field named by its label without showing it, as a search field shows its placeholder |
| `select` | `id`, `label`, `value`, and `options`, an array of `{"value", "label"}`, shown as buttons; `label_hidden`, optional, as for `input` |
| `list` | `items`, an array of components |
| `table` | `columns`, an array of header texts, and `rows`, arrays of components |
| `divider` | None |
| `menu` | `id`, `label`, and `items`, an array of `{"id", "label"}`, shown as a button that opens the items; `icon`, optional: `more`, for a small button of three dots named by `label`, as beside an item of a list |
| `card` | `id`, `children`; `draggable`, optional, a boolean |
| `board` | `id`, and `lanes`, an array of `{"id", "title", "cards"}` where `cards` is an array of `card` components, shown side by side and scrolled horizontally |

Any component may also carry:

- `name`, a name of the plugin's own for the part, of lowercase letters,
  digits, and hyphens, at most 64 bytes, which themes and the plugin's
  stylesheet use to style it ([Themes](themes.md), section 10);
- `variant`, the part's meaning, one of `card`, `badge`, `accent`, `muted`,
  `subtle`, `success`, `warning`, and `danger`, which the client draws with the
  theme's colors for that meaning.

Text may be given as an object keyed by language tag. Unknown fields are
ignored, and a component of an unknown type is shown as nothing.

User actions on controls are sent to the plugin as `view.event`:

| Control | `value` |
| --- | --- |
| `button` | `null` |
| `checkbox` | The new state, a boolean |
| `input` | The current text, sent when the field loses focus, on Enter in a single-line field, or when a button of the same view is pressed, before that button's event |
| `select` | The chosen option's `value` |
| `menu` | The chosen item's `id` |
| `card` | `null` when it is activated (clicked, or Enter on it) |
| `board` | `{"move": card, "lane": lane, "index": n}` when a draggable card is moved, by dragging or with the keyboard |

Draggable cards of a board can also be moved without a pointer: each offers a
"Move to…" action that lists the lanes and positions, so boards stay operable
with the keyboard alone (requirement 2.5).

`view` is the identifier given in `view.open`, or, for a dialog returned by
`command.run`, the command's identifier. The plugin returns the updated view,
which replaces the shown one. A view's events are sent one at a time, in the
order they happened, and the client shows each answer before sending the
next. A field whose text the user has not changed since it was sent takes
the value the plugin returns, also while it has focus, as a field emptied
after the button beside it used its text. When a view changes its
document, other views of the document, as in another pane, are asked for
again. Plugins
do not draw outside images, run scripts in the client, or style the client:
views follow the client's theme, keyboard operation, and accessibility. A
plugin styles only its own views, with names, variants, and an optional
stylesheet in the same language as themes, with the same freedom and limits,
which themes override ([Themes](themes.md), sections 8 and 10).

`view.open`, `view.event`, and `render` carry the theme in use as `theme`:

```json
{ "mode": "dark",
  "colors": { "background": "#1e2128", "foreground": "#e6e8eb",
              "muted": "#9aa1ab", "accent": "#5e81ac", "border": "#3b4048",
              "success": "#7fb37a", "warning": "#e0b25c", "danger": "#e06c75" },
  "fonts": { "text": "IBM Plex Sans", "mono": "IBM Plex Mono" } }
```

so that images, such as diagrams, use the theme's colors. When the theme
changes, the client renders again and sends `view.theme` with the new `theme`
to each open view; the plugin may return an updated view.

### 5.9 Events

```
"events": ["document.opened", "document.saved", "documents.changed"]
```

The client tells a plugin that declares them what happens, with `event`:

- `document.opened`: another document became the active one, in the
  focused tab;
- `document.saved`: the active document was saved;
- `documents.changed`: the documents of the workspace shown changed:
  created, renamed, moved, or deleted, on this device or another.

The request gives the plugin the workspace shown, and the document the
event is about, which it may read and keep plugin data in, as for a
document given in any request (section 3). The plugin answers `null`; what
it changes is sent, and it opens nothing (section 2.4).

## 6. Limits

| Resource | Limit | Desktop | Web |
| --- | --- | --- | --- |
| Memory | 256 MiB per instance | Store limits in Wasmtime | The module's memory declared with a maximum of at most 256 MiB, which the browser enforces |
| CPU time | 2 s per request, 10 s per background task, not counting time spent in host functions | Epoch interruption in Wasmtime, with the deadline restored after each host function | Termination of the plugin's worker, with the timer paused during host functions |
| Renderer output | 4 MiB of SVG | Checked by the client | Checked by the client |
| Host calls | 10,000 per request | Counted by the client | Counted by the client |

## 7. Installation

- **Official plugins** are bundled with the clients, installed and enabled by
  default where the requirements say so, such as the Mermaid and mathematics
  renderers (F-EDIT-6) and the journal ([Journal](plugins/journal.md),
  F-EXT-7), and updated with the client. The desktop client
  embeds the modules built in `plugins/` (`cargo build --release --target
  wasm32-unknown-unknown`) when they exist at build time. Otherwise, and
  when `REFMD_PLUGIN_DIR` names a directory, it reads them at run time. A
  missing renderer leaves its blocks unrendered, and the preview says how to
  build it; the client never stops working for lack of one.
- **Other plugins** are installed from a file or an HTTPS URL, chosen in
  the menu of the Install button of the plugins' settings, as themes are in
  the appearance settings; an address is typed in a field that opens under
  the button and says what is wrong with an address it cannot use. Before
  installing, the client shows the plugin's name, publisher, version,
  description, requested capabilities, and module hash, and grants nothing
  until the user grants it.
- **Updates** of a plugin installed from a URL are offered by the client and
  applied only with the user's confirmation. An update that asks for more
  capabilities is not granted them until the user grants them again.
- **Identity.** A plugin's identifier is chosen by its author, so the client
  does not trust it alone. A module continues an installed plugin, keeping
  its grants, settings, and secrets, only if it was downloaded from the
  address the installed plugin came from. A module from a file or from
  another address that claims an installed plugin's identifier is another
  plugin: the client installs it only if the user chooses to replace the
  installed one, and the replacement starts with nothing granted, no
  settings, and no secrets. Plugin data in workspaces is kept under the
  identifier, so the client tells the user that the new plugin reads it. The
  identifiers of official plugins cannot be taken.
- **Uninstalling** deletes the plugin's module and its secrets on the device,
  unless the user chooses to keep the secrets for a later installation. Its
  data in workspaces stays.
- **Recommended plugins.** A member holding `manage_workspace` can list
  recommended plugins in the workspace settings, each with its identifier,
  source URL, and module hash, which are encrypted with the workspace's other
  private settings (wire format, `RecommendedPlugin`). Members are offered to
  install them, as installations of their own; a module whose hash differs
  from the recommended one is refused.

Installed modules, their grants, and their settings are device settings
(storage, section 4).

Both clients perform the host functions that use the engine, documents,
folders, plugin data, and secrets, with `refmd_engine::plugin_host`, so that
the rules below are the same on each.

The desktop client hosts plugins as follows:

- It names a workspace by the base64url form of its identifier, and a
  document or folder by `{workspace}.{resource}`, so plugin data that names
  documents means the same on every device.
- `documents:read` and `documents:write` cover the workspaces the user ticks
  for the plugin; a document given in a request is readable regardless.
- `credentials` keeps a plugin's secrets in the device's encrypted store, whose
  key the platform credential store holds; they are deleted with the device's
  data when the user signs out.
- A workspace's plugin data resource is a resource of type `plugin-data`
  titled with the plugin's identifier. If two devices create one at the same
  time, every device uses the one with the lowest identifier.
- Each enabled plugin runs on its own thread, started on its first request and
  restarted when its grants or settings change.

The web client hosts plugins as follows:

- Each plugin runs in a dedicated worker of its own (`refmd_plugins::worker`),
  started when the plugin is first needed. The page gives it the module, with
  its memory's declared maximum lowered to 256 MiB
  (`refmd_plugins::browser`), and the plugin's grants; the worker checks
  every host call with the same dispatcher as the desktop.
- A host call returns before the plugin continues, so the worker waits for
  the page's answers on a shared buffer, which needs the page to be
  cross-origin isolated. The worker answers `time.now` and `network.fetch`
  itself, the latter with a synchronous request that the browser sends
  without cookies to other origins and only to servers that allow it by
  CORS; requests to the client's own origin are refused. The page shows
  notifications, and passes the host functions that use documents, plugin
  data, and secrets to the engine worker, which performs them with the same
  rules as the desktop (`refmd_engine::plugin_host`); secrets are kept in the
  worker's encrypted store.
- Background tasks run in the plugin's worker as on the desktop
  (section 5.7), while the workbench is open in a tab.
- A request runs out of CPU time when the page's timer fires first. The timer
  pauses while the page performs a host call or a network request runs; the
  current time is answered in the worker and counts. A request may make
  10,000 host calls and run for a minute of wall-clock time in all; past
  either, or out of CPU time, the page terminates the worker and starts a
  new one for the next request.
- The official renderers and the journal are published by
  `mix refmd.web_plugins` at `/plugins/web/{hash}.wasm`, named by their
  SHA-384 hashes, with a manifest of their contributions that the client
  embeds when it is built. The client fetches a module when a block or a
  document first needs it and checks it against its hash; the browser and
  the service worker keep it.

What both clients do with contributions, apart from running plugins, is in
`crates/app/src/shared/plugins`: reading contributions from manifests, views,
documents of plugin-defined types, panes, decorations, insertions, and
processing. A client provides a `PluginHost`, which lists the installed
plugins and sends requests, through its backend; the web client's runtime
provides one in the browser. `plugins/sample` is a plugin with one
contribution of each kind, which the clients' tests run and which is not
bundled.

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
