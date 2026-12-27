// AssemblyScript helpers for RefMD native WebAssembly plugins (`@refmdio/sdk/assembly`).

@external("refmd", "call")
declare function refmdHostCall(ptr: usize, len: usize): u64;

export function refmdAlloc(size: usize): usize {
  if (size == 0) return 0;
  return heap.alloc(size);
}

export function refmdDealloc(ptr: usize, _size: usize): void {
  if (ptr != 0) heap.free(ptr);
}

export function readRequest(ptr: usize, len: usize): string {
  if (ptr == 0 || len == 0) {
    if (ptr != 0) refmdDealloc(ptr, len);
    return "";
  }
  const text = String.UTF8.decodeUnsafe(ptr, len, false);
  refmdDealloc(ptr, len);
  return text;
}

export function packResponse(jsonText: string): u64 {
  const encoded = String.UTF8.encode(jsonText, false);
  const len = encoded.byteLength;
  const ptr = refmdAlloc(len);
  memory.copy(ptr, changetype<usize>(encoded), len);
  return ((<u64>ptr) << 32) | (<u64>len);
}

export function hostCall(jsonPayload: string): string {
  const encoded = String.UTF8.encode(jsonPayload, false);
  const len = encoded.byteLength;
  const ptr = refmdAlloc(len);
  memory.copy(ptr, changetype<usize>(encoded), len);
  const packed = refmdHostCall(ptr, len);
  refmdDealloc(ptr, len);
  const rPtr = <usize>(packed >> 32);
  const rLen = <usize>(packed & 0xffffffff);
  const reply = String.UTF8.decodeUnsafe(rPtr, rLen, false);
  refmdDealloc(rPtr, rLen);
  return reply;
}

export function hostCallMethod(method: string, paramsJson: string = "{}"): string {
  return hostCall(`{"method":"${method}","params":${paramsJson}}`);
}

// 46 canonical host API wrappers (kept in parity with sdk/host-api.json).
export function hostTimeNow(): string { return hostCallMethod("time.now"); }
export function hostTimeOffset(): string { return hostCallMethod("time.offset"); }
export function hostDocumentsList(paramsJson: string = "{}"): string { return hostCallMethod("documents.list", paramsJson); }
export function hostDocumentsQuery(paramsJson: string = "{}"): string { return hostCallMethod("documents.query", paramsJson); }
export function hostDocumentGet(paramsJson: string): string { return hostCallMethod("document.get", paramsJson); }
export function hostDocumentCreate(paramsJson: string): string { return hostCallMethod("document.create", paramsJson); }
export function hostDocumentEdit(paramsJson: string): string { return hostCallMethod("document.edit", paramsJson); }
export function hostDocumentRename(paramsJson: string): string { return hostCallMethod("document.rename", paramsJson); }
export function hostDocumentMove(paramsJson: string): string { return hostCallMethod("document.move", paramsJson); }
export function hostDocumentDelete(paramsJson: string): string { return hostCallMethod("document.delete", paramsJson); }
export function hostSearch(paramsJson: string): string { return hostCallMethod("search", paramsJson); }
export function hostLinksOutgoing(paramsJson: string): string { return hostCallMethod("links.outgoing", paramsJson); }
export function hostLinksBacklinks(paramsJson: string): string { return hostCallMethod("links.backlinks", paramsJson); }
export function hostHistoryList(paramsJson: string): string { return hostCallMethod("history.list", paramsJson); }
export function hostHistoryGet(paramsJson: string): string { return hostCallMethod("history.get", paramsJson); }
export function hostCommentsList(paramsJson: string): string { return hostCallMethod("comments.list", paramsJson); }
export function hostCommentsCreate(paramsJson: string): string { return hostCallMethod("comments.create", paramsJson); }
export function hostCommentsResolve(paramsJson: string): string { return hostCallMethod("comments.resolve", paramsJson); }
export function hostFoldersList(paramsJson: string = "{}"): string { return hostCallMethod("folders.list", paramsJson); }
export function hostFolderCreate(paramsJson: string): string { return hostCallMethod("folder.create", paramsJson); }
export function hostFolderRename(paramsJson: string): string { return hostCallMethod("folder.rename", paramsJson); }
export function hostFolderMove(paramsJson: string): string { return hostCallMethod("folder.move", paramsJson); }
export function hostFolderDelete(paramsJson: string): string { return hostCallMethod("folder.delete", paramsJson); }
export function hostAttachmentsList(paramsJson: string): string { return hostCallMethod("attachments.list", paramsJson); }
export function hostAttachmentGet(paramsJson: string): string { return hostCallMethod("attachment.get", paramsJson); }
export function hostAttachmentCreate(paramsJson: string): string { return hostCallMethod("attachment.create", paramsJson); }
export function hostAttachmentDelete(paramsJson: string): string { return hostCallMethod("attachment.delete", paramsJson); }
export function hostDataGet(paramsJson: string): string { return hostCallMethod("data.get", paramsJson); }
export function hostDataSet(paramsJson: string): string { return hostCallMethod("data.set", paramsJson); }
export function hostDataPatch(paramsJson: string): string { return hostCallMethod("data.patch", paramsJson); }
export function hostCredentialsGet(paramsJson: string): string { return hostCallMethod("credentials.get", paramsJson); }
export function hostCredentialsSet(paramsJson: string): string { return hostCallMethod("credentials.set", paramsJson); }
export function hostNetworkFetch(paramsJson: string): string { return hostCallMethod("network.fetch", paramsJson); }
export function hostNetworkStream(paramsJson: string): string { return hostCallMethod("network.stream", paramsJson); }
export function hostNetworkCancel(paramsJson: string): string { return hostCallMethod("network.cancel", paramsJson); }
export function hostSettingsGet(): string { return hostCallMethod("settings.get"); }
export function hostSettingsSet(paramsJson: string): string { return hostCallMethod("settings.set", paramsJson); }
export function hostWorkspaceOpen(paramsJson: string): string { return hostCallMethod("workspace.open", paramsJson); }
export function hostWorkspaceTabs(): string { return hostCallMethod("workspace.tabs"); }
export function hostCommandsList(): string { return hostCallMethod("commands.list"); }
export function hostCommandsRun(paramsJson: string): string { return hostCallMethod("commands.run", paramsJson); }
export function hostViewUpdate(paramsJson: string): string { return hostCallMethod("view.update", paramsJson); }
export function hostViewTimer(paramsJson: string): string { return hostCallMethod("view.timer", paramsJson); }
export function hostViewPresence(paramsJson: string): string { return hostCallMethod("view.presence", paramsJson); }
export function hostNotify(paramsJson: string): string { return hostCallMethod("notify", paramsJson); }
export function hostProgressSet(paramsJson: string): string { return hostCallMethod("progress.set", paramsJson); }
