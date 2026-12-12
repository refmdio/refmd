// RefMD AssemblyScript plugin: compiles TypeScript syntax directly to tiny native WebAssembly.

@external("refmd", "call")
declare function refmdCall(ptr: usize, len: usize): u64;

export function refmd_alloc(size: usize): usize {
  if (size == 0) return 0;
  return heap.alloc(size);
}

export function refmd_dealloc(ptr: usize, _size: usize): void {
  if (ptr != 0) heap.free(ptr);
}

function packString(text: string): u64 {
  const encoded = String.UTF8.encode(text, false);
  const len = encoded.byteLength;
  const ptr = refmd_alloc(len);
  memory.copy(ptr, changetype<usize>(encoded), len);
  return ((<u64>ptr) << 32) | (<u64>len);
}

function hostCall(jsonPayload: string): string {
  const encoded = String.UTF8.encode(jsonPayload, false);
  const len = encoded.byteLength;
  const ptr = refmd_alloc(len);
  memory.copy(ptr, changetype<usize>(encoded), len);
  const packed = refmdCall(ptr, len);
  refmd_dealloc(ptr, len);
  const rPtr = <usize>(packed >> 32);
  const rLen = <usize>(packed & 0xffffffff);
  const reply = String.UTF8.decodeUnsafe(rPtr, rLen, false);
  refmd_dealloc(rPtr, rLen);
  return reply;
}

export function refmd_handle(ptr: usize, len: usize): u64 {
  const req = String.UTF8.decodeUnsafe(ptr, len, false);
  if (req.includes('"plugin.activate"')) {
    return packString('{"result":null}');
  }
  if (req.includes('"command.run"')) {
    hostCall('{"method":"notifications.show","params":{"text":"Hello from AssemblyScript plugin!"}}');
    return packString('{"result":{"ok":true}}');
  }
  return packString('{"error":{"code":"not_found","message":"unknown method"}}');
}
