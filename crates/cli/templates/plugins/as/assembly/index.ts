// RefMD AssemblyScript plugin: compiles TypeScript syntax directly to tiny native WebAssembly.
import {
  hostCall,
  packResponse,
  readRequest,
  refmdAlloc,
  refmdDealloc,
} from "@refmdio/plugin-sdk/assembly";

export function refmd_alloc(size: usize): usize {
  return refmdAlloc(size);
}

export function refmd_dealloc(ptr: usize, size: usize): void {
  refmdDealloc(ptr, size);
}

export function refmd_handle(ptr: usize, len: usize): u64 {
  const req = readRequest(ptr, len);
  if (req.includes('"plugin.activate"')) {
    return packResponse('{"result":null}');
  }
  if (req.includes('"command.run"')) {
    hostCall(
      '{"method":"notify","params":{"title":"AssemblyScript Plugin","body":"Hello from AssemblyScript plugin!"}}',
    );
    return packResponse('{"result":{"ok":true}}');
  }
  return packResponse(
    '{"error":{"code":"not_found","message":"unknown method"}}',
  );
}
