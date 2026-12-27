/**
 * RefMD Micro-WASI TypeScript / JavaScript Plugin SDK (`@refmdio/sdk`).
 *
 * Works inside RefMD's sandboxed `refmd-js-runtime.wasm` (Boa on Micro-WASI)
 * across Desktop and Web clients.
 */

export interface RefmdHostBridge {
  call(method: string, params?: Record<string, unknown>): unknown;
  log(...args: unknown[]): void;
}

declare global {
  // Provided at runtime by `refmd-js-runtime.wasm`.
  // eslint-disable-next-line no-var
  var RefMD: RefmdHostBridge | undefined;
  // eslint-disable-next-line no-var
  var __refmd_handle:
    | ((method: string, params: Record<string, unknown>) => unknown)
    | undefined;
}

export type PluginHandler = (
  method: string,
  params: Record<string, unknown>,
) => unknown;

export interface DocumentSummary {
  document: string;
  workspace: string;
  title: string;
  path?: string;
  type?: string;
  parent?: string | null;
  [key: string]: unknown;
}

export interface FolderSummary {
  folder: string;
  workspace: string;
  title?: string;
  path?: string;
  parent?: string | null;
  [key: string]: unknown;
}

export interface DocumentFilter {
  folder?: string;
  tag?: string;
  type?: string;
  front_matter?: Record<string, unknown>;
}

export interface DocumentQuery {
  workspace?: string;
  fields?: string[];
  filter?: DocumentFilter;
}

export interface DocumentMetadata {
  document: string;
  workspace: string;
  title: string;
  type?: string;
  parent?: string | null;
  path?: string;
  tags?: string[];
  front_matter?: unknown;
  headings?: unknown[];
  links?: unknown[];
  embeds?: unknown[];
  block_ids?: unknown[];
  tasks?: unknown[];
  created?: number | null;
  modified?: number | null;
  length?: number | null;
  [key: string]: unknown;
}

export interface SearchQuery {
  query: string;
  workspace?: string;
  limit?: number;
}

export interface SearchHit {
  document: string;
  workspace: string;
  title: string;
  path?: string;
  excerpt?: string;
}

export interface OutgoingLink {
  document: string | null;
  title: string | null;
  path: string | null;
  text: string;
}

export interface DocumentRevision {
  version: string;
  at: number;
  mine: boolean;
  author: string | null;
}

export interface DocumentSnapshot extends DocumentRevision {
  document: string;
  text: string;
}

export interface CommentEntry {
  comment: string;
  author: string | null;
  mine: boolean;
  text: string;
  created: number;
  edited: number | null;
  deleted: boolean;
}

export interface CommentThread {
  thread: string;
  resolved: boolean;
  range: SelectionRange | null;
  comments: CommentEntry[];
}

export interface CreateCommentRequest {
  document: string;
  text: string;
  thread?: string | null;
  range?: SelectionRange | null;
}

export interface CreatedComment {
  thread: string;
  comment: string;
}

export interface ResolvedCommentThread {
  thread: string;
  resolved: boolean;
}

export interface DocumentContent {
  document: string;
  workspace?: string;
  title?: string;
  type?: string;
  text: string;
  [key: string]: unknown;
}

export interface CreateDocumentRequest {
  workspace: string;
  title: string;
  type?: string;
  parent?: string | null;
  text?: string;
}

export interface CreatedDocument {
  document: string;
}

export interface EditDocumentRequest {
  document: string;
  text?: string;
  start?: number;
  end?: number;
  insert?: string;
}

export interface CreatedFolder {
  folder: string;
}

export interface AttachmentInfo {
  attachment: string;
  name: string;
  type?: string;
  size?: number | null;
}

export interface AttachmentContent {
  name?: string;
  type?: string;
  content: string;
}

export interface CreateAttachmentRequest {
  document: string;
  name: string;
  type: string;
  content: string;
}

export interface CreatedAttachment {
  attachment: string;
  link: string;
}

export type DataPlace =
  | { workspace: string }
  | { document: string }
  | { type_document: string };

export interface FetchRequest {
  url: string;
  method?: string;
  headers?: Record<string, string>;
  body?: string;
}

export interface FetchResponse {
  status: number;
  headers: Record<string, string> | [string, string][];
  body?: string | null;
}

export type StreamFormat = "auto" | "sse" | "lines" | "bytes";

export interface StreamRequest extends FetchRequest {
  format?: StreamFormat;
  instance?: string | null;
}

export interface StartedStream {
  stream: string;
}

export interface SelectionRange {
  start: number;
  end: number;
}

export interface OpenPosition {
  offset?: number;
  line?: number;
  heading?: string;
  select?: SelectionRange;
}

export interface OpenTarget {
  document?: string;
  view?: string;
  place?: string;
  position?: OpenPosition;
}

export interface OpenTab {
  pane: string;
  document?: string | null;
  view?: string | null;
  title: string;
  active: boolean;
}

export interface ClientCommand {
  command: string;
  title: string;
}

function bridge(): RefmdHostBridge {
  const g = globalThis.RefMD;
  if (!g) {
    throw new Error(
      "RefMD host bridge is unavailable outside refmd-js-runtime.wasm",
    );
  }
  return g;
}

/** Calls any RefMD host function declared in `sdk/host-api.json`. */
export function call<T = unknown>(
  method: string,
  params: Record<string, unknown> = {},
): T {
  return bridge().call(method, params) as T;
}

/** Writes a diagnostic message to Micro-WASI stderr (shown in Settings -> Plugins). */
export function log(...args: unknown[]): void {
  if (globalThis.RefMD) {
    globalThis.RefMD.log(...args);
  } else {
    console.error(...args);
  }
}

/** Registers the plugin request handler on `globalThis.__refmd_handle`. */
export function definePlugin(handler: PluginHandler): PluginHandler {
  globalThis.__refmd_handle = handler;
  return handler;
}

/** Typed wrappers for every RefMD host API method. */
export const host = {
  // Time
  timeNow(): number {
    return call<number>("time.now");
  },
  timeOffset(): number {
    return call<number>("time.offset");
  },

  // Documents
  documentsList(workspace?: string): DocumentSummary[] {
    return call<DocumentSummary[]>(
      "documents.list",
      workspace ? { workspace } : {},
    );
  },
  documentsQuery(query: DocumentQuery = {}): DocumentMetadata[] {
    return call<DocumentMetadata[]>(
      "documents.query",
      query as Record<string, unknown>,
    );
  },
  documentGet(document: string): DocumentContent {
    return call<DocumentContent>("document.get", { document });
  },
  documentCreate(request: CreateDocumentRequest): CreatedDocument {
    return call<CreatedDocument>(
      "document.create",
      request as unknown as Record<string, unknown>,
    );
  },
  documentEdit(request: EditDocumentRequest): void {
    call("document.edit", request as unknown as Record<string, unknown>);
  },
  documentRename(document: string, title: string): void {
    call("document.rename", { document, title });
  },
  documentMove(document: string, parent: string | null = null): void {
    call("document.move", { document, parent });
  },
  documentDelete(document: string): void {
    call("document.delete", { document });
  },
  search(query: SearchQuery): SearchHit[] {
    return call<SearchHit[]>(
      "search",
      query as unknown as Record<string, unknown>,
    );
  },
  linksOutgoing(document: string): OutgoingLink[] {
    return call<OutgoingLink[]>("links.outgoing", { document });
  },
  linksBacklinks(document: string): DocumentSummary[] {
    return call<DocumentSummary[]>("links.backlinks", { document });
  },
  historyList(document: string, limit?: number): DocumentRevision[] {
    return call<DocumentRevision[]>(
      "history.list",
      limit !== undefined ? { document, limit } : { document },
    );
  },
  historyGet(document: string, version: string): DocumentSnapshot {
    return call<DocumentSnapshot>("history.get", { document, version });
  },

  // Comments
  commentsList(document: string): CommentThread[] {
    return call<CommentThread[]>("comments.list", { document });
  },
  commentsCreate(request: CreateCommentRequest): CreatedComment {
    return call<CreatedComment>(
      "comments.create",
      request as unknown as Record<string, unknown>,
    );
  },
  commentsResolve(
    document: string,
    thread: string,
    resolved: boolean,
  ): ResolvedCommentThread {
    return call<ResolvedCommentThread>("comments.resolve", {
      document,
      thread,
      resolved,
    });
  },

  // Folders
  foldersList(workspace?: string): FolderSummary[] {
    return call<FolderSummary[]>(
      "folders.list",
      workspace ? { workspace } : {},
    );
  },
  folderCreate(
    workspace: string,
    title: string,
    parent: string | null = null,
  ): CreatedFolder {
    return call<CreatedFolder>("folder.create", { workspace, title, parent });
  },
  folderRename(folder: string, title: string): void {
    call("folder.rename", { folder, title });
  },
  folderMove(folder: string, parent: string | null = null): void {
    call("folder.move", { folder, parent });
  },
  folderDelete(folder: string): void {
    call("folder.delete", { folder });
  },

  // Attachments
  attachmentsList(document: string): AttachmentInfo[] {
    return call<AttachmentInfo[]>("attachments.list", { document });
  },
  attachmentGet(attachment: string): AttachmentContent {
    return call<AttachmentContent>("attachment.get", { attachment });
  },
  attachmentCreate(request: CreateAttachmentRequest): CreatedAttachment {
    return call<CreatedAttachment>(
      "attachment.create",
      request as unknown as Record<string, unknown>,
    );
  },
  attachmentDelete(attachment: string): boolean {
    const res = call<{ deleted?: boolean }>("attachment.delete", {
      attachment,
    });
    return Boolean(res?.deleted);
  },

  // Data & Credentials
  dataGet<T = unknown>(place: DataPlace): T | null {
    return call<T | null>("data.get", { place });
  },
  dataSet(place: DataPlace, value: unknown): void {
    call("data.set", { place, value });
  },
  dataPatch(place: DataPlace, ops: Record<string, unknown>[]): void {
    call("data.patch", { place, ops });
  },
  credentialGet(name: string): string | null {
    return call<string | null>("credentials.get", { name });
  },
  credentialSet(name: string, value: string | null): void {
    call("credentials.set", { name, value });
  },

  // Network
  fetch(request: FetchRequest): FetchResponse {
    return call<FetchResponse>("network.fetch", { ...request });
  },
  networkStream(request: StreamRequest): StartedStream {
    return call<StartedStream>("network.stream", { ...request });
  },
  networkCancel(stream: string): void {
    call("network.cancel", { stream });
  },

  // Settings
  settingsGet<T = unknown>(): T | null {
    return call<T | null>("settings.get");
  },
  settingsSet(value: unknown): void {
    call("settings.set", { value });
  },

  // Workspace & Commands
  workspaceOpen(target: OpenTarget): void {
    call("workspace.open", target as Record<string, unknown>);
  },
  workspaceTabs(): OpenTab[] {
    return call<OpenTab[]>("workspace.tabs");
  },
  commandsList(): ClientCommand[] {
    return call<ClientCommand[]>("commands.list");
  },
  commandsRun(command: string): void {
    call("commands.run", { command });
  },

  // UI & Progress
  viewUpdate(instance: string, updates: unknown[]): void {
    call("view.update", { instance, updates });
  },
  viewTimer(
    instance: string,
    id: string,
    delayMs: number | null,
    repeat = false,
  ): void {
    call("view.timer", { instance, id, delay_ms: delayMs, repeat });
  },
  viewPresence(instance: string, state: unknown): void {
    call("view.presence", { instance, state: state ?? null });
  },
  notify(title: string, body = ""): void {
    call("notify", { title, body });
  },
  progressSet(
    label: string,
    current?: number | null,
    total?: number | null,
  ): void {
    call("progress.set", {
      label,
      current: current ?? null,
      total: total ?? null,
    });
  },
  progressClear(): void {
    host.progressSet("", null, null);
  },
};
