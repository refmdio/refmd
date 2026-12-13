//go:build wasip1

package refmd

import "unsafe"

//go:wasmimport refmd call
func refmdCall(ptr uint32, length uint32) uint64

var allocations = map[uint32][]byte{}

//go:wasmexport refmd_alloc
func refmdAlloc(size uint32) uint32 {
	if size == 0 {
		return 0
	}
	buf := make([]byte, size)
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
	defer refmdDealloc(ptr, length)
	reqBytes := unsafe.Slice((*byte)(unsafe.Pointer(uintptr(ptr))), length)
	out := Dispatch(reqBytes)
	outPtr := refmdAlloc(uint32(len(out)))
	copy(allocations[outPtr], out)
	return (uint64(outPtr) << 32) | uint64(len(out))
}

func invokeHost(request []byte) []byte {
	ptr := refmdAlloc(uint32(len(request)))
	copy(allocations[ptr], request)
	packed := refmdCall(ptr, uint32(len(request)))
	refmdDealloc(ptr, uint32(len(request)))
	rPtr := uint32(packed >> 32)
	rLen := uint32(packed)
	reply := make([]byte, rLen)
	copy(reply, unsafe.Slice((*byte)(unsafe.Pointer(uintptr(rPtr))), rLen))
	refmdDealloc(rPtr, rLen)
	return reply
}
