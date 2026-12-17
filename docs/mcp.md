# Model Context Protocol Server

`refmd mcp` lets AI tools work with the user's RefMD documents through the
[Model Context Protocol](https://modelcontextprotocol.io/specification/2026-07-28)
(MCP). It is part of the [command-line client](cli.md): AI tools can either
start it as a subprocess over standard input and output, or connect to it over
**Streamable HTTP** (`refmd mcp --http`) with Bearer or OAuth 2.1 authentication.
Documents are always decrypted locally on the user's device, and changes are
encrypted there and synchronized like any other change.

## 1. Setup

Give the AI tool a device of its own with limited access, so that it can use
only the workspaces it needs:

1. Sign in with the command-line client as a device with limited access, in a
   data directory of its own:

   ```sh
   refmd --data-dir ~/.local/share/refmd-mcp login --restricted --server https://refmd.example
   ```

2. On a device of the account, approve the new device with limited access:
   the prompt that RefMD shows for the request offers limited access, the
   workspaces, and whether the device may change documents; or run
   `refmd device add --restricted --workspace Notes [--edit]`. Approve only if
   both devices show the same emoji.

The device's certificate then names its workspaces and permissions, and it
receives the keys of those workspaces only (section 5). Without `--restricted`,
`refmd login` asks for full access, which suits a person's own command line but
would give an AI tool every workspace of the account; `refmd mcp` therefore
refuses to run on a device with full access unless `--full-device` is given.

Then configure the AI tool to start `refmd mcp` with that data directory. Most
tools accept a configuration like this:

```json
{
  "mcpServers": {
    "refmd": {
      "command": "refmd",
      "args": ["--data-dir", "/home/me/.local/share/refmd-mcp", "mcp"]
    }
  }
}
```

| Option | Meaning |
| --- | --- |
| `--read-only` | Offers only the tools that read (section 2). |
| `--workspace WORKSPACE` | Makes only this workspace visible, by name or `@id`. May be given several times. Without it, every workspace the device can use is visible. |
| `--offline` | Uses the copy on this device without connecting to the server. Changes are sent by the next `refmd` command that synchronizes. |
| `--allow-shared` | Allows changes that share links expose (section 5). |
| `--full-device` | Runs on a device with full access to the account, serving all its workspaces. |
| `--name NAME` | Display name advertised on live presence cursors while reading or editing documents (`REFMD_MCP_NAME`; defaults to the MCP client's `clientInfo.name` or `"AI Agent"`). |
| `--http [ADDR]` | Serves MCP Streamable HTTP at `/mcp` instead of stdio (defaults to `127.0.0.1:8787`). |
| `--token SECRET` | Static Bearer token and OAuth approval secret (`REFMD_MCP_TOKEN`; auto-generated at startup when omitted). |
| `--no-auth` | Disables authentication on loopback `--http` bindings (refused on non-loopback addresses or with `--public-url`). |
| `--public-url URL` | External HTTPS origin (`REFMD_MCP_PUBLIC_URL`, e.g. `https://mcp.example.com`) advertised in OAuth 2.1 metadata when exposed behind a reverse proxy or tunnel for remote Custom Connectors (Meta Muse, Claude, ChatGPT). |
| `--allow-origin ORIGIN` | Additional allowed browser `Origin` headers for `--http`; may be repeated. |
| `--server`, `--data-dir`, `--timeout` | As for every `refmd` command. |

### Streamable HTTP and Remote Connectors (Meta Muse, Claude, ChatGPT)

To connect a Streamable HTTP client locally (for example, Muse Code or Cursor):

```sh
refmd --data-dir ~/.local/share/refmd-mcp mcp --http 127.0.0.1:8787
```

It prints a generated Bearer token and serves `/mcp` over Streamable HTTP with
strict `Origin` validation and per-session `MCP-Session-Id` tracking.

To connect a remote AI Custom Connector that uses OAuth 2.1 (Meta Muse, Claude,
ChatGPT) while keeping RefMD's server zero-knowledge, run `refmd mcp --http`
on your own machine or trusted host behind an HTTPS tunnel or reverse proxy
(such as Tailscale Funnel, Cloudflare Tunnel, or Caddy):

```sh
refmd --data-dir ~/.local/share/refmd-mcp mcp \
  --http 127.0.0.1:8787 \
  --public-url https://mcp.example.com
```

Then register `https://mcp.example.com/mcp` as a Custom Connector. The server
exposes RFC 9728 (`/.well-known/oauth-protected-resource`), RFC 8414
(`/.well-known/oauth-authorization-server`), RFC 7591 dynamic client
registration (`/oauth/register`), and OAuth 2.1 PKCE `S256` (`/oauth/authorize`
and `/oauth/token`). Approving a client on `/oauth/authorize` requires entering
the operator's server token (`REFMD_MCP_TOKEN` or the generated startup token).
`refmd share mcp --http` supports the exact same flags for a single guest share
link.

The server writes only protocol messages to standard output, and diagnostics
to standard error. It exits when standard input ends. For guest access to an
end-to-end encrypted share link without an account, `refmd share mcp` runs a
separate guest MCP server (`refmd-share`, URI scheme `refmd-share://document/{id}`).

## 2. Tools

| Tool | Changes | Does |
| --- | --- | --- |
| `list_workspaces` | | Lists the visible workspaces. |
| `list_documents` | | Lists the documents and folders of a workspace or folder, or of every visible workspace, with their paths and URIs. `recursive` (default true) includes folders' contents, and `limit` (default 500) bounds the result. |
| `search_documents` | | Searches titles and text for a word or phrase, ignoring case, and returns matching documents with an excerpt. |
| `read_document` | | Returns a document's text. |
| `create_document` | Yes | Creates a Markdown document at a path that does not exist yet; `create_folders` creates missing folders. |
| `edit_document` | Yes | Applies edits, each replacing `old_text`, which must occur exactly once, with `new_text`. Either every edit applies or none does. |
| `replace_document` | Yes | Replaces a document's whole text, after the user confirms it. |
| `create_folder` | Yes | Creates a folder. |
| `move_item` | Yes | Moves a document or folder into a folder of the same workspace, or to its top level. |
| `rename_item` | Yes | Gives a document or folder a new title. |
| `trash_item` | Yes | Moves a document or folder, with everything in it, to the trash, from which the user can restore it, after the user confirms it. |

Each tool declares a JSON Schema for its arguments and annotations that state
whether it only reads, whether it may overwrite or remove what others see
(`replace_document`, `trash_item`), and whether repeating it has no further
effect. Results carry structured content and JSON text; for `read_document`,
the first text block holds the document's metadata JSON, the second text block
holds the raw document text, and `structuredContent` holds both under
`{"document": ..., "text": ...}`. When connected, `read_document`,
`create_document`, `edit_document`, and `replace_document` also advertise live
presence on the active document.

A tool that cannot do what it was asked, for example because a path does not
exist or `old_text` is ambiguous, returns a result with `isError` set and a
message that says how to correct the call. Edits to a document are merged with
concurrent edits by others; `edit_document` changes only the edited parts,
while `replace_document` overwrites concurrent edits to the parts it replaces.

No tool deletes permanently: `trash_item` moves to the trash, which the user
empties.

`replace_document` and `trash_item` need the user's confirmation of each call,
which names the document or folder:

- A client that can ask the user (MCP elicitation in form mode) is asked to,
  and the change is made only if the user accepts. With revision 2026-07-28 the
  call returns an `input_required` result that the client retries with the
  user's answer; the request state it carries is valid once, for ten minutes,
  and for the same arguments only. With earlier revisions the server sends an
  `elicitation/create` request during the call, if the client declared
  elicitation in its `initialize` request.
- Otherwise the call fails with a message that asks the model to ask the user
  and to call again with `confirm: true`. This relies on the model and the AI
  tool's own confirmation of tool calls, so prefer clients that support
  elicitation.

## 3. Referring to Documents

Tools accept a document or folder in either of two forms:

- **URI:** `refmd://items/{workspace}/{item}`, where both identifiers are
  base64url without padding. Every result that names an item includes its
  `uri`, which stays the same when the item is renamed or moved.
- **Path:** the workspace's name, then folder titles and the title, separated
  by `/`, as in [Command-Line Client](cli.md), section 3.

Workspaces are given by name or `@id`.

## 4. Resources

Every Markdown document of the visible workspaces is a resource with its URI,
its path as its name, and the media type `text/markdown`. Documents of
plugin-defined types are `text/plain`. Folders are not resources. The resource
template `refmd://items/{workspace}/{item}` describes the URIs. Reading a
resource returns the document's text. Reading a URI outside the visible
workspaces, or of an item in the trash, fails as a resource that does not
exist.

## 5. Scope and Permissions

What the server can see and change is bounded by the device it runs as, by its
options, and by the account's role:

- **A device with limited access** (a restricted device;
  [Key Hierarchy](crypto/key-hierarchy.md), section 2.4) holds a certificate
  that names its workspaces, or single documents, and its permissions there. It
  receives the keys of those workspaces only, so it cannot decrypt anything
  else, and the server offers only the workspaces and documents of the
  certificate. It changes documents only where the certificate grants `edit`,
  and moves to the trash only where it grants `delete`; with neither, the
  server offers only the reading tools.
- **A device with full access** holds the keys of every workspace of the
  account. The options below limit what the server offers, not what the device
  can decrypt. When the server runs as such a device, it says so on standard
  error.
- `--workspace` limits the visible workspaces further, and `--read-only`
  removes the tools that change workspaces; calling one fails as an unknown
  tool.
- In each workspace, the account's role must hold `automation` for **any**
  MCP operation (including listing workspaces, listing/searching/reading
  documents, and reading resources); workspaces where the account lacks
  `automation` are hidden as nonexistent. Changes additionally require `edit`
  for creating, changing, moving, and renaming, and `delete` for moving to the
  trash ([Authorization](security/authorization.md), section 2).

Workspaces and documents outside these bounds are reported as not existing,
in the same way as names that exist nowhere.

**Share links.** Anyone holding a share link reads the document or folder it
names and everything beneath it ([Authorization](security/authorization.md)).
A model that was tricked by text in a document could copy private content into
such a place. Without `--allow-shared`, the server therefore refuses to create
documents or folders in a folder that an active share link covers, to move
items into one, and to edit, replace, or rename an item that one covers; the
result tells the model to leave the change to the user. Results describe a
covered item with `share_link`: `view`, `comment`, or `edit`, the level of the
most permissive link that covers it.

## 6. Synchronization

The server synchronizes with the RefMD server in the background while it runs,
so tools see changes made elsewhere. A tool that changes a workspace sends the
change before it returns. If the RefMD server cannot be reached, the change is
kept on the device, sent later, and the result carries a warning.

## 7. Protocol

- **Transport:** standard input and output (one JSON-RPC 2.0 message per line),
  or MCP Streamable HTTP (`POST /mcp`, `DELETE /mcp`) with `--http`, plus
  OAuth 2.1 (`PKCE S256` + RFC 9728 / RFC 8414 / RFC 7591).
- **Revisions:** 2026-07-28, with the protocol version and client capabilities
  in each request's `_meta`, and `server/discover`. Earlier revisions
  (2025-11-25, 2025-06-18, 2025-03-26, and 2024-11-05) are served after an
  `initialize` request, which selects the requested revision if it is one of
  these and 2025-11-25 otherwise.
- **Capabilities:** tools and resources. The server sends no notifications and
  does not support subscriptions, prompts, or completion. It uses the client's
  elicitation capability, in form mode, to ask for confirmations (section 2):
  through `input_required` results in revision 2026-07-28, and through
  `elicitation/create` requests in earlier revisions. Responses that arrive
  after the server stopped waiting for them are ignored.
- **Errors:** unknown methods return `-32601`, unknown tools and malformed
  parameters `-32602`, unsupported protocol versions `-32022` with the
  supported versions, and resources that do not exist `-32602` with the URI.
- **Caching:** in revision 2026-07-28, the discovery result and the lists of
  tools and resource templates may be reused for an hour; lists and contents of
  resources are immediately stale.
- **Pagination:** `resources/list` returns up to 1,000 resources per page.

## 8. Security

- An AI tool receives the plaintext of every document it reads or searches,
  and the service that runs its model may receive it too. Anyone who can read
  content can copy it ([Threat Model](security/threat-model.md), N4). Limit the
  server with `--workspace` and `--read-only` to what the tool needs.
- Documents may contain text written by others, including instructions aimed
  at the AI tool. Keep the AI tool's confirmation of tool calls enabled for
  tools that change workspaces. The server asks the user before replacing
  text or moving to the trash, and refuses changes that share links would
  expose unless `--allow-shared` is given (sections 2 and 5).
- Give the AI tool a device with limited access (section 1), so that a
  compromised tool or server process can reach only the workspaces of that
  device's certificate. A device's access is revoked from another device of
  the account.
- Changes the server makes are signed by its device and attributed to the
  account.
