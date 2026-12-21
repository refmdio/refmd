//! RefMD Micro-WASI plugin written in Zig.
//! Compiles to a tiny (~20 KiB) wasm32-wasi reactor module.

const std = @import("std");
const allocator = std.heap.wasm_allocator;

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

fn logStderr(msg: []const u8) void {
    const iov = [1]Ciovec{.{ .buf = msg.ptr, .len = msg.len }};
    var written: usize = 0;
    _ = fd_write(2, &iov, 1, &written);
}

export fn refmd_alloc(size: u32) u32 {
    if (size == 0) return 0;
    const slice = allocator.alloc(u8, size) catch return 0;
    return @intCast(@intFromPtr(slice.ptr));
}

export fn refmd_dealloc(ptr: u32, size: u32) void {
    if (ptr == 0 or size == 0) return;
    const slice: [*]u8 = @ptrFromInt(ptr);
    allocator.free(slice[0..size]);
}

fn returnJson(json_bytes: []const u8) u64 {
    const out_ptr = refmd_alloc(@intCast(json_bytes.len));
    if (out_ptr == 0) return 0;
    const dst: [*]u8 = @ptrFromInt(out_ptr);
    @memcpy(dst[0..json_bytes.len], json_bytes);
    return (@as(u64, out_ptr) << 32) | @as(u64, json_bytes.len);
}

fn hostCall(payload: []const u8) void {
    const req_ptr = refmd_alloc(@intCast(payload.len));
    if (req_ptr == 0) return;
    const dst: [*]u8 = @ptrFromInt(req_ptr);
    @memcpy(dst[0..payload.len], payload);
    const packed_reply = call(req_ptr, @intCast(payload.len));
    refmd_dealloc(req_ptr, @intCast(payload.len));
    const reply_ptr: u32 = @truncate(packed_reply >> 32);
    const reply_len: u32 = @truncate(packed_reply);
    refmd_dealloc(reply_ptr, reply_len);
}

export fn refmd_handle(ptr: u32, len: u32) u64 {
    defer refmd_dealloc(ptr, len);
    const raw: [*]const u8 = @ptrFromInt(ptr);
    const req = raw[0..len];

    if (std.mem.indexOf(u8, req, "\"plugin.activate\"") != null) {
        logStderr("Zig Micro-WASI plugin activated!\n");
        return returnJson("{\"result\":null}");
    }
    if (std.mem.indexOf(u8, req, "\"command.run\"") != null) {
        hostCall("{\"method\":\"notify\",\"params\":{\"title\":\"Zig Plugin\",\"body\":\"Hello from Zig Micro-WASI plugin!\"}}");
        return returnJson("{\"result\":{\"ok\":true}}");
    }
    return returnJson("{\"error\":{\"code\":\"not_found\",\"message\":\"unknown method\"}}");
}
