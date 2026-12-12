//! RefMD Micro-WASI Zig Plugin SDK (`sdk/zig`).
//!
//! Import as a Zig module (`@import("refmd")`) and expose `refmd_alloc`,
//! `refmd_dealloc`, and `refmd_handle` when compiling for `wasm32-wasi`.

const std = @import("std");

pub const allocator = std.heap.wasm_allocator;

extern "refmd" fn call(ptr: u32, len: u32) u64;

const Ciovec = extern struct {
    buf: [*]const u8,
    len: usize,
};

extern "wasi_snapshot_preview1" fn fd_write(
    fd: u32,
    iovs: [*]const Ciovec,
    iovs_len: usize,
    nwritten: *usize,
) u32;

/// Writes a diagnostic message to Micro-WASI stderr (captured in Settings -> Plugins).
pub fn log(msg: []const u8) void {
    const iov = [1]Ciovec{.{ .buf = msg.ptr, .len = msg.len }};
    var written: usize = 0;
    _ = fd_write(2, &iov, 1, &written);
}

/// Allocates `size` bytes inside linear memory for the RefMD host ABI.
pub fn alloc(size: u32) u32 {
    if (size == 0) return 0;
    const slice = allocator.alloc(u8, size) catch return 0;
    return @intCast(@intFromPtr(slice.ptr));
}

/// Frees a buffer previously allocated by `alloc`.
pub fn dealloc(ptr: u32, size: u32) void {
    if (ptr == 0 or size == 0) return;
    const slice: [*]u8 = @ptrFromInt(ptr);
    allocator.free(slice[0..size]);
}

/// Copies `json_bytes` into a host-owned buffer and returns `(ptr << 32) | len`.
pub fn returnJson(json_bytes: []const u8) u64 {
    const out_ptr = alloc(@intCast(json_bytes.len));
    if (out_ptr == 0) return 0;
    const dst: [*]u8 = @ptrFromInt(out_ptr);
    @memcpy(dst[0..json_bytes.len], json_bytes);
    return (@as(u64, out_ptr) << 32) | @as(u64, json_bytes.len);
}

/// Invokes a RefMD host call (`refmd.call`) and returns the newly allocated reply slice.
/// Caller owns the returned slice and must free it with `allocator.free`.
pub fn hostCall(payload: []const u8) ![]u8 {
    const req_ptr = alloc(@intCast(payload.len));
    if (req_ptr == 0) return error.OutOfMemory;
    const dst: [*]u8 = @ptrFromInt(req_ptr);
    @memcpy(dst[0..payload.len], payload);
    const packed_reply = call(req_ptr, @intCast(payload.len));
    dealloc(req_ptr, @intCast(payload.len));
    const reply_ptr: u32 = @truncate(packed_reply >> 32);
    const reply_len: u32 = @truncate(packed_reply);
    if (reply_ptr == 0 or reply_len == 0) return allocator.alloc(u8, 0);
    const raw: [*]u8 = @ptrFromInt(reply_ptr);
    return raw[0..reply_len];
}

/// Reads an incoming request buffer slice from `(ptr, len)`.
pub fn requestSlice(ptr: u32, len: u32) []const u8 {
    if (ptr == 0 or len == 0) return &[_]u8{};
    const raw: [*]const u8 = @ptrFromInt(ptr);
    return raw[0..len];
}
