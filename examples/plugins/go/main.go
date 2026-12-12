//go:generate sh -c "GOOS=wasip1 GOARCH=wasm go build -buildmode=c-shared -o dist/raw.wasm . && go run ./cmd/pack -in dist/raw.wasm -out dist/go.wasm"

package main

import (
	"encoding/json"
	"fmt"
	"os"
	"unsafe"
)

//go:wasmimport refmd call
func refmdCall(ptr uint32, length uint32) uint64

var allocations = map[uint32][]byte{}

//go:wasmexport refmd_alloc
func refmdAlloc(size uint32) uint32 {
	buf := make([]byte, size)
	if size == 0 {
		return 0
	}
	ptr := uint32(uintptr(unsafe.Pointer(&buf[0])))
	allocations[ptr] = buf
	return ptr
}

//go:wasmexport refmd_dealloc
func refmdDealloc(ptr uint32, _ uint32) {
	delete(allocations, ptr)
}

//go:wasmexport refmd_handle
func refmdHandle(ptr uint32, length uint32) uint64 {
	reqBytes := unsafe.Slice((*byte)(unsafe.Pointer(uintptr(ptr))), length)
	var req struct {
		Method string         `json:"method"`
		Params map[string]any `json:"params"`
	}
	_ = json.Unmarshal(reqBytes, &req)
	resp := handle(req.Method, req.Params)
	out, _ := json.Marshal(resp)
	outPtr := refmdAlloc(uint32(len(out)))
	copy(allocations[outPtr], out)
	return (uint64(outPtr) << 32) | uint64(len(out))
}

func hostCall(method string, params any) (map[string]any, error) {
	raw, err := json.Marshal(map[string]any{"method": method, "params": params})
	if err != nil {
		return nil, err
	}
	ptr := refmdAlloc(uint32(len(raw)))
	copy(allocations[ptr], raw)
	packed := refmdCall(ptr, uint32(len(raw)))
	refmdDealloc(ptr, uint32(len(raw)))
	rPtr := uint32(packed >> 32)
	rLen := uint32(packed)
	respBytes := unsafe.Slice((*byte)(unsafe.Pointer(uintptr(rPtr))), rLen)
	var out map[string]any
	err = json.Unmarshal(respBytes, &out)
	refmdDealloc(rPtr, rLen)
	return out, err
}

func handle(method string, params map[string]any) map[string]any {
	switch method {
	case "plugin.activate":
		fmt.Fprintln(os.Stderr, "Go Micro-WASI plugin activated!")
		return map[string]any{"result": nil}
	case "command.run":
		_, _ = hostCall("notifications.show", map[string]any{"text": "Hello from Go Micro-WASI plugin!"})
		return map[string]any{"result": map[string]any{"ok": true}}
	default:
		return map[string]any{"error": map[string]any{"code": "not_found", "message": "unknown method: " + method}}
	}
}

func main() {}
