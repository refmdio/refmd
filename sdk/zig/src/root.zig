//! RefMD Micro-WASI Zig Plugin SDK (`sdk/zig`).
//!
//! Import as a Zig module (`@import("refmd")`) and expose `refmd_alloc`,
//! `refmd_dealloc`, and `refmd_handle` when compiling for `wasm32-wasi`.

const std = @import("std");
const builtin = @import("builtin");

const is_wasm = builtin.target.cpu.arch.isWasm();

pub const allocator: std.mem.Allocator = if (is_wasm)
    std.heap.wasm_allocator
else
    std.heap.page_allocator;

/// Optional host call hook used in native `zig build test` runs.
pub var test_host_fn: ?*const fn (payload: []const u8) []u8 = null;

const WasmImports = struct {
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
};

/// Writes a diagnostic message to Micro-WASI stderr (captured in Settings -> Plugins).
pub fn log(msg: []const u8) void {
    if (is_wasm) {
        const iov = [1]WasmImports.Ciovec{.{ .buf = msg.ptr, .len = msg.len }};
        var written: usize = 0;
        _ = WasmImports.fd_write(2, &iov, 1, &written);
    }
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
    if (!is_wasm) {
        if (test_host_fn) |hook| {
            return hook(payload);
        }
        return allocator.dupe(u8, "{\"error\":{\"code\":\"failed\",\"message\":\"no host outside wasm\"}}");
    }
    const req_ptr = alloc(@intCast(payload.len));
    if (req_ptr == 0) return error.OutOfMemory;
    const dst: [*]u8 = @ptrFromInt(req_ptr);
    @memcpy(dst[0..payload.len], payload);
    const packed_reply = WasmImports.call(req_ptr, @intCast(payload.len));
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

/// Builds `{"method":"<method>","params":<params_json>}` and invokes `hostCall`.
pub fn callMethod(method: []const u8, params_json: []const u8) ![]u8 {
    const payload = try std.fmt.allocPrint(
        allocator,
        "{{\"method\":\"{s}\",\"params\":{s}}}",
        .{ method, params_json },
    );
    defer allocator.free(payload);
    return hostCall(payload);
}

// ============================================================================
// Typed / Named Host API wrappers (all 46 methods from sdk/host-api.json)
// ============================================================================

pub fn timeNow() ![]u8 {
    return callMethod("time.now", "{}");
}

pub fn timeOffset() ![]u8 {
    return callMethod("time.offset", "{}");
}

pub fn documentsList(params_json: []const u8) ![]u8 {
    return callMethod("documents.list", params_json);
}

pub fn documentsQuery(params_json: []const u8) ![]u8 {
    return callMethod("documents.query", params_json);
}

pub fn documentGet(params_json: []const u8) ![]u8 {
    return callMethod("document.get", params_json);
}

pub fn documentCreate(params_json: []const u8) ![]u8 {
    return callMethod("document.create", params_json);
}

pub fn documentEdit(params_json: []const u8) ![]u8 {
    return callMethod("document.edit", params_json);
}

pub fn documentRename(params_json: []const u8) ![]u8 {
    return callMethod("document.rename", params_json);
}

pub fn documentMove(params_json: []const u8) ![]u8 {
    return callMethod("document.move", params_json);
}

pub fn documentDelete(params_json: []const u8) ![]u8 {
    return callMethod("document.delete", params_json);
}

pub fn search(params_json: []const u8) ![]u8 {
    return callMethod("search", params_json);
}

pub fn linksOutgoing(params_json: []const u8) ![]u8 {
    return callMethod("links.outgoing", params_json);
}

pub fn linksBacklinks(params_json: []const u8) ![]u8 {
    return callMethod("links.backlinks", params_json);
}

pub fn historyList(params_json: []const u8) ![]u8 {
    return callMethod("history.list", params_json);
}

pub fn historyGet(params_json: []const u8) ![]u8 {
    return callMethod("history.get", params_json);
}

pub fn commentsList(params_json: []const u8) ![]u8 {
    return callMethod("comments.list", params_json);
}

pub fn commentsCreate(params_json: []const u8) ![]u8 {
    return callMethod("comments.create", params_json);
}

pub fn commentsResolve(params_json: []const u8) ![]u8 {
    return callMethod("comments.resolve", params_json);
}

pub fn foldersList(params_json: []const u8) ![]u8 {
    return callMethod("folders.list", params_json);
}

pub fn folderCreate(params_json: []const u8) ![]u8 {
    return callMethod("folder.create", params_json);
}

pub fn folderRename(params_json: []const u8) ![]u8 {
    return callMethod("folder.rename", params_json);
}

pub fn folderMove(params_json: []const u8) ![]u8 {
    return callMethod("folder.move", params_json);
}

pub fn folderDelete(params_json: []const u8) ![]u8 {
    return callMethod("folder.delete", params_json);
}

pub fn attachmentsList(params_json: []const u8) ![]u8 {
    return callMethod("attachments.list", params_json);
}

pub fn attachmentGet(params_json: []const u8) ![]u8 {
    return callMethod("attachment.get", params_json);
}

pub fn attachmentCreate(params_json: []const u8) ![]u8 {
    return callMethod("attachment.create", params_json);
}

pub fn attachmentDelete(params_json: []const u8) ![]u8 {
    return callMethod("attachment.delete", params_json);
}

pub fn dataGet(params_json: []const u8) ![]u8 {
    return callMethod("data.get", params_json);
}

pub fn dataSet(params_json: []const u8) ![]u8 {
    return callMethod("data.set", params_json);
}

pub fn dataPatch(params_json: []const u8) ![]u8 {
    return callMethod("data.patch", params_json);
}

pub fn credentialGet(params_json: []const u8) ![]u8 {
    return callMethod("credentials.get", params_json);
}

pub fn credentialSet(params_json: []const u8) ![]u8 {
    return callMethod("credentials.set", params_json);
}

pub fn fetch(params_json: []const u8) ![]u8 {
    return callMethod("network.fetch", params_json);
}

pub fn networkStream(params_json: []const u8) ![]u8 {
    return callMethod("network.stream", params_json);
}

pub fn networkCancel(params_json: []const u8) ![]u8 {
    return callMethod("network.cancel", params_json);
}

pub fn settingsGet() ![]u8 {
    return callMethod("settings.get", "{}");
}

pub fn settingsSet(params_json: []const u8) ![]u8 {
    return callMethod("settings.set", params_json);
}

pub fn workspaceOpen(params_json: []const u8) ![]u8 {
    return callMethod("workspace.open", params_json);
}

pub fn workspaceTabs() ![]u8 {
    return callMethod("workspace.tabs", "{}");
}

pub fn commandsList() ![]u8 {
    return callMethod("commands.list", "{}");
}

pub fn commandsRun(params_json: []const u8) ![]u8 {
    return callMethod("commands.run", params_json);
}

pub fn viewUpdate(params_json: []const u8) ![]u8 {
    return callMethod("view.update", params_json);
}

pub fn viewTimer(params_json: []const u8) ![]u8 {
    return callMethod("view.timer", params_json);
}

pub fn viewPresence(params_json: []const u8) ![]u8 {
    return callMethod("view.presence", params_json);
}

pub fn notify(params_json: []const u8) ![]u8 {
    return callMethod("notify", params_json);
}

pub fn progressSet(params_json: []const u8) ![]u8 {
    return callMethod("progress.set", params_json);
}

pub fn progressClear() ![]u8 {
    return progressSet("{\"label\":\"\",\"current\":null,\"total\":null}");
}

test "all 46 host API wrappers build valid JSON envelopes" {
    const State = struct {
        var count: usize = 0;
        fn mock(payload: []const u8) []u8 {
            count += 1;
            return allocator.dupe(u8, payload) catch unreachable;
        }
    };
    State.count = 0;
    test_host_fn = &State.mock;
    defer test_host_fn = null;

    const replies = [_][]u8{
        try timeNow(),
        try timeOffset(),
        try documentsList("{}"),
        try documentsQuery("{}"),
        try documentGet("{\"document\":\"d1\"}"),
        try documentCreate("{\"workspace\":\"w1\",\"title\":\"T\"}"),
        try documentEdit("{\"document\":\"d1\",\"text\":\"hi\"}"),
        try documentRename("{\"document\":\"d1\",\"title\":\"T2\"}"),
        try documentMove("{\"document\":\"d1\",\"parent\":null}"),
        try documentDelete("{\"document\":\"d1\"}"),
        try search("{\"query\":\"q\"}"),
        try linksOutgoing("{\"document\":\"d1\"}"),
        try linksBacklinks("{\"document\":\"d1\"}"),
        try historyList("{\"document\":\"d1\"}"),
        try historyGet("{\"document\":\"d1\",\"version\":\"0000000000000001:0\"}"),
        try commentsList("{\"document\":\"d1\"}"),
        try commentsCreate("{\"document\":\"d1\",\"text\":\"hi\"}"),
        try commentsResolve("{\"document\":\"d1\",\"thread\":\"t1\",\"resolved\":true}"),
        try foldersList("{}"),
        try folderCreate("{\"workspace\":\"w1\",\"title\":\"F\"}"),
        try folderRename("{\"folder\":\"f1\",\"title\":\"F2\"}"),
        try folderMove("{\"folder\":\"f1\",\"parent\":null}"),
        try folderDelete("{\"folder\":\"f1\"}"),
        try attachmentsList("{\"document\":\"d1\"}"),
        try attachmentGet("{\"attachment\":\"a1\"}"),
        try attachmentCreate("{\"document\":\"d1\",\"name\":\"a.png\",\"type\":\"image/png\",\"content\":\"AA==\"}"),
        try attachmentDelete("{\"attachment\":\"a1\"}"),
        try dataGet("{\"place\":{\"workspace\":\"w1\"}}"),
        try dataSet("{\"place\":{\"workspace\":\"w1\"},\"value\":1}"),
        try dataPatch("{\"place\":{\"workspace\":\"w1\"},\"ops\":[]}"),
        try credentialGet("{\"name\":\"tok\"}"),
        try credentialSet("{\"name\":\"tok\",\"value\":\"s\"}"),
        try fetch("{\"url\":\"https://example.com\"}"),
        try networkStream("{\"url\":\"http://localhost:11434/api/chat\"}"),
        try networkCancel("{\"stream\":\"stream-1\"}"),
        try settingsGet(),
        try settingsSet("{\"value\":{}}"),
        try workspaceOpen("{\"document\":\"d1\"}"),
        try workspaceTabs(),
        try commandsList(),
        try commandsRun("{\"command\":\"new_tab\"}"),
        try viewUpdate("{\"instance\":\"v1\",\"updates\":[]}"),
        try viewTimer("{\"instance\":\"v1\",\"id\":\"t1\",\"delay_ms\":50,\"repeat\":true}"),
        try viewPresence("{\"instance\":\"v1\",\"state\":null}"),
        try notify("{\"title\":\"Hi\",\"body\":\"\"}"),
        try progressSet("{\"label\":\"Sync\",\"current\":1,\"total\":2}"),
    };
    defer for (replies) |r| allocator.free(r);

    try std.testing.expectEqual(@as(usize, 46), State.count);
    for (replies) |r| {
        try std.testing.expect(std.mem.indexOf(u8, r, "\"method\":\"") != null);
        try std.testing.expect(std.mem.indexOf(u8, r, "\"params\":") != null);
    }
}
