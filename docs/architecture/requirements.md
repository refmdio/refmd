# Requirements

RefMD is an end-to-end encrypted, local-first, decentralized Markdown workspace
for individuals and small teams. It offers the editing model and extensibility
of a personal knowledge base, real-time collaboration (including cross-server
federated collaboration via `@handle:server` invitations), and sharing, while
servers store only ciphertext. It can be self-hosted or used as a hosted
service.

Security properties are specified in the [threat model](security/threat-model.md)
and the [cryptographic specifications](crypto/algorithms.md). This document states what the
product does and the qualities it must have.

## 1. Functional Requirements

### 1.1 Editing

- **F-EDIT-1** Members edit Markdown documents together in real time. Concurrent
  edits merge without conflicts.
- **F-EDIT-2** A document can be shown as plain Markdown, as the view (the
  rendered document, read-only), or in rendered editing (WYSIWYG); the mode
  is chosen per tab, with an optional WASI-sandboxed Neovim mode. A split view
  shows plain Markdown with the view in a pane beside it, which shows the text
  as it is typed and follows the documents the plain pane shows. How documents
  open, in one of these or as a split view, is a personal preference
  synchronized end-to-end encrypted across the account's full devices; it
  applies to a document opened anew, and a document the pane has a tab of shows
  as it was left. A document of a plugin's type shows in its plugin's view, in
  one pane.
- **F-EDIT-3** Documents open in tabs, and the window can be split into
  multiple panes. The layout is restored when the application restarts.
- **F-EDIT-4** A command palette lists every command. Users can change keyboard
  shortcuts.
- **F-EDIT-5** Editors see the cursors and selections of other people editing
  the same document. Presence information is encrypted like content.
- **F-EDIT-6** Mermaid diagrams and mathematical formulas are rendered in
  rendered-editing and preview modes. Rendering is provided by official plugins
  that are installed and enabled by default.
- **F-EDIT-7** Code blocks are highlighted by the language their opening fence
  names, and plain Markdown by its Markdown, in the colors of the theme in
  use, the same in both clients.
- **F-EDIT-8** YAML front matter at the start of a document is rendered and
  edited in rendered-editing mode through an interactive structured properties
  widget (keys, values, lists, tags, and booleans); plain Markdown source mode
  and invalid front matter edit it as raw YAML.

### 1.2 Organization

- **F-ORG-1** A user can belong to multiple workspaces. Each workspace contains
  a tree of folders and documents.
- **F-ORG-2** Documents can carry tags.
- **F-ORG-3** Documents can link to each other, and each document lists the
  documents that link to it. Typing `[[` in the Markdown source suggests the
  workspace's documents, narrowed by what follows, and puts in a link to the
  chosen one. Resting the pointer on a link to a document, in the view or in
  rendered editing, shows the document in a preview beside it, which stays
  while the pointer is on the link or the preview; on a link to an address,
  it shows the address.
- **F-ORG-4** Full-text search covers titles, bodies, and tags. Search indexes
  are built and queried on the client.
- **F-ORG-5** Deleted documents and folders move to a trash, from which they can
  be restored until the trash is emptied or its retention period ends.

### 1.3 History and Files

- **F-HIST-1** Each document keeps a history of versions. Users can view a past
  version and restore it.
- **F-HIST-2** Documents can embed attachments, such as images. Attachments are
  encrypted like content. PDF attachments are shown in the application, by
  an official plugin that is installed and enabled by default.
- **F-HIST-3** Users can import Markdown files and folders, including folders
  of notes with wiki links and embedded files, and export documents as
  Markdown files. Export produces plaintext and
  is an explicit action.

### 1.4 Sharing and Collaboration

- **F-SHARE-1** Workspace owners invite members by email or federated handle
  (`@localpart:server`) and assign roles. Invitations can be sent to many
  recipients at once, and invited people are added without the inviter and the
  invitee being online at the same time. Members can verify each other's
  identity at any time; verification is not required to add a member.
- **F-SHARE-2** Members can create share links to a document or folder. Each
  link grants view, comment, or edit permission, and can have an expiry and a
  guest limit. People who open a link participate as guests without an account.
  A guest invitation is a share link for one named guest. The Share popover
  lists links (permissions, expiry, guest limit, copy, revoke) alongside a
  Publishing tab (F-SHARE-4).
- **F-SHARE-3** Members and guests with the corresponding permission can
  comment on documents. Comments are encrypted like content. A thread is on
  a range of a document's text, which it follows through edits and whose
  text the document marks, or on the whole document. The comments of the
  focused document show in the sidebar beside it, in the order of their
  text, with their authors and times: a thread is started on the selection
  from a command, its shortcut, or the editor's menu, and written there;
  picking a thread shows its text; one's own comments are edited and
  deleted, threads resolved and reopened, and resolved threads, threads
  whose text was deleted, and a search are kept apart. Typing `@` in a
  comment suggests the workspace's members by name and address, and the
  chosen member is mentioned (F-SHARE-5).
- **F-SHARE-4** Members with the corresponding permission can publish documents
  as public web pages (with optional custom slugs, folder/site index grouping,
  auto-generated table of contents, RSS 2.0 feeds, `/sitemap.xml`, custom
  themes, and Open Graph PNG cards). Publication stores the document as
  plaintext and is an explicit action. Published pages show diagrams and
  formulas as images, and ask search engines not to list them unless the
  publisher allows it.
- **F-SHARE-5** Users receive notifications about mentions, shares, and security
  events, such as a new device or a changed identity key. Notification content
  is encrypted, except where it describes server-visible events.

### 1.5 Extensions

- **F-EXT-1** Plugins extend the client with:
  - commands, in the command palette, the ribbon, menus, and toolbars, and
    choices that the user narrows by typing;
  - views of their own design, written as templates and stylesheets: in
    dialogs, tabs, both sidebars, panes beside documents, the status bar,
    and headers above documents;
  - renderers that turn embedded notations, such as fenced code blocks, into
    images or views, and inline parts that change how matching text is
    shown;
  - document types with their own views, and previews that show Markdown
    documents in another form beside their text as it is typed;
  - editor extensions, such as panes, decorations, parts among the text,
    keys, pasting, completion, and text insertion;
  - decorations of the file tree and tabs;
  - document processing, such as conversion, formatting, and import and export
    formats;
  - access to documents' metadata, search, attachments, and the client's
    commands;
  - events, plugin data, settings, and background tasks.

  Documents of plugin-defined types and plugin data are encrypted and
  synchronized like documents. Plugins run isolated from the application and
  from each other, and receive only the capabilities a user grants them, such as
  reading or changing documents, storing credentials, or contacting a specific
  network origin.
- **F-EXT-2** A plugin's network access is an explicit transfer of plaintext
  outside end-to-end encryption and requires the user's grant for each origin.
- **F-EXT-3** Synchronization with Git repositories over HTTPS and SSH is
  provided as a built-in client feature ([Git Synchronization](../guides/git-sync.md)).
- **F-EXT-4** AI tools integrate through the Model Context Protocol with the
  command-line client, which acts as a server for them as a device with
  restricted permissions (F-EXT-5).
- **F-EXT-5** Automation clients without a user interface, such as command-line
  tools, participate as devices with restricted permissions.
- **F-EXT-6** Each user installs plugins on their own devices and grants their
  capabilities. A workspace can list recommended plugins, which its members are
  offered to install. A document of a plugin-defined type opens only in clients
  that have its plugin, and other clients show which plugin it needs.
- **F-EXT-7** Eight official plugins are preinstalled and enabled by default
  (personal-scope: `mermaid`, `math`, `pdf`, `converter`; workspace-scope:
  `journal`, `slides`, `bases`, `canvas`), running under the same sandbox and
  capability rules as third-party plugins ([Plugins](../developers/plugin-api.md), section 8).
- **F-EXT-8** The plugin interface is sufficient for the kinds of plugins
  people use in note-taking applications, as [Plugins](../developers/plugin-api.md), section
  10, lists them, except those that would leave the plugins' confinement,
  such as running programs on the device.

### 1.6 Accounts and Administration

- **F-ACCT-1** A deployment supports five login methods: password, passkey,
  OpenID Connect, GitHub OAuth2, and one-time codes sent by email. The operator
  chooses which methods are enabled. Each user registers at least one enabled
  method.
- **F-ACCT-2** An operator can issue a one-time login code from the server's
  command line, for users who have lost every registered method.
- **F-ACCT-3** Registration can be restricted to invited users.
- **F-ACCT-4** Operators administer a self-hosted deployment through a
  command-line tool.
- **F-ACCT-5** An audit log records security-relevant changes, such as
  membership, roles, share links, and devices, and records encrypted activity
  entries describing who performed which action on which resource. Members with
  the corresponding permission can read the audit log of their workspace.

### 1.7 Appearance

- **F-APP-1** The interface follows the system's light or dark appearance, and
  users can choose light or dark instead. The clients include a high-contrast
  theme and the themes that GPUI Kit publishes.
- **F-APP-2** Users can install themes that change the interface's colors,
  fonts, radii, shadows, and syntax highlighting, and the look and layout of
  named parts of the interface and of rendered documents. Themes are data:
  they cannot run code, contact the network, or read documents.
- **F-APP-3** A theme can declare settings, such as an accent color, that
  users adjust, and can bring its own fonts and background images.
- **F-APP-4** Themes are installed from a file, URL, or CLI (`refmd theme`)
  and updated like plugins. Appearance preferences, per-theme custom settings,
  and active custom `.refmd-theme` packages up to 2 MiB synchronize end-to-end
  encrypted across the account's full devices ([Themes](../developers/themes.md), section 9).
- **F-APP-5** Themes cannot hide or disguise security warnings,
  verification codes, permission prompts, or warnings before content leaves
  its encryption. A theme can always be turned off, even when it makes the
  interface hard to use, and users can make any theme meet the contrast of
  section 2.5.

The theme format is specified in [Themes](../developers/themes.md).

## 2. Non-Functional Requirements

### 2.1 Platforms

| Platform | Supported versions |
| --- | --- |
| macOS | 13 and later |
| Windows | 10 (22H2) and 11 |
| Linux | Current releases of major distributions, on Wayland and X11 |
| Web | The two most recent major versions of Chrome, Edge, Firefox, and Safari |
| iOS and Android | The web client, installed as a web app; on iOS, added to the Home Screen |

All platforms provide the same functionality, except where a platform lacks a
capability, such as file system access in a browser.

### 2.2 Scale

Each workspace supports at least:

| Measure | Value |
| --- | --- |
| Members | 50 |
| Documents and folders | 10,000 |
| Concurrent editors of one document | 10 |
| Markdown text of one document | 1 MiB |
| One attachment | 100 MiB |

### 2.3 Performance

Targets apply to a desktop client on a current laptop and to a web client in a
current browser on the same hardware, with a network round-trip time of at most
100 ms to the server.

| Measure | Target |
| --- | --- |
| An edit becomes visible to other editors (95th percentile) | 250 ms |
| Opening a locally cached document of 100 KiB | 500 ms |
| Opening a document of 100 KiB that is not cached | 2 s |
| Replacing all keys of a workspace with 10,000 resources | 2 s |
| Search across 10,000 documents | 200 ms |
| A plugin's preview shows a keystroke, for a document of 50 slides (95th percentile) | 200 ms |
| Initial web download, compressed, excluding fonts loaded on demand | 10 MiB |

### 2.4 Offline Use

- Users can open, edit, and create documents without a network connection.
  Local data is stored encrypted on the device.
- Changes made offline synchronize when the connection returns and merge with
  concurrent changes.
- Changes to membership, roles, share links, and devices require a connection.

### 2.5 Accessibility

- The desktop and web clients meet WCAG 2.2 level AA.
- The desktop client exposes its interface to platform assistive technology on
  macOS, Windows, and Linux.
- The web client exposes its interface to screen readers through a document
  object model that mirrors the application's accessibility tree.
- Every function is operable with a keyboard alone.

### 2.6 Internationalization

- The interface of the desktop and web clients and the server's pages and
  emails are available in English, Japanese, German, French, Korean, and
  Simplified Chinese, and further languages can be added as translations. The
  command-line client and the MCP server are in English only.
- Content supports all of Unicode, and text input supports input method editors
  on every platform.
- The web client loads fonts for Japanese and other large scripts on demand.

### 2.7 Deployment and Operation

- RefMD can be self-hosted or used as a hosted service. Both use the same
  server software.
- A deployment can run on a single node, and a documented standard
  configuration provides redundancy: multiple application nodes, a replicated
  PostgreSQL database with failover, and S3-compatible object storage.
- Operators can back up and restore the database and object storage, including
  restoration to a point in time. Backups contain ciphertext, account data,
  server-visible metadata, and published documents.
- History and trash retention periods are configurable: the operator sets
  bounds and defaults, and each workspace chooses within them.
- Native client releases are signed.

### 2.8 Technology and Licensing

- The server is written in Elixir with Phoenix and Ecto, and stores data in
  PostgreSQL. The clients are written in Rust, and the desktop and web
  interfaces use GPUI and GPUI Kit.
- One Rust core implements cryptography, canonical encoding, verification, and
  synchronization for the clients and the server.
- The software is licensed under MIT or Apache-2.0, at the user's option.

The technology stack, dependency policy, and verification suites are specified
in [Technology](overview.md).

## 3. Status

RefMD is under development. These requirements are not met yet:

- **Accessibility** (section 2.5). The web client does not expose its
  interface to screen readers yet ([Accessibility](accessibility.md),
  section 5).
- **Platforms** (section 2.1). The desktop client has been tested on Linux
  only: its macOS and Windows packages are built by the release workflow but
  have not been run on those systems. The web client has been tested in
  Chromium; Safari, Firefox, and iOS devices have not been tested.
