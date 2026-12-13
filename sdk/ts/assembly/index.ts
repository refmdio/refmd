// AssemblyScript helpers for RefMD native WebAssembly plugins (`@refmdio/plugin-sdk/assembly`).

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
