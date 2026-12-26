//! Micro-WASI (`wasi_snapshot_preview1`) safe subset for RefMD plugins.
//!
//! RefMD plugins remain core WebAssembly modules with a single capability
//! channel (`refmd::call`), so one `.wasm` binary runs unchanged on Desktop
//! (Wasmtime) and Web (browser `WebAssembly.instantiate`).
//!
//! To unlock multi-language toolchains (`wasm32-wasip1` Rust, Go `GOOS=wasip1`,
//! TinyGo, Zig, C/C++ `wasi-sdk`, QuickJS/Javy TypeScript, Lua) without
//! weakening E2EE confinement (threat model C10/C11), the host exposes ONLY a
//! minimal, strictly sandboxed subset of `wasi_snapshot_preview1`:
//!
//! - `random_get`: OS / Web Crypto CSPRNG (chunked, bounds-checked).
//! - `clock_time_get` / `clock_res_get`: `REALTIME` and `MONOTONIC` only,
//!   quantized to 1 ms (`CLOCK_QUANTUM_NS`) to mitigate timing side channels.
//! - `fd_write` (fd 1 stdout / fd 2 stderr ONLY): captured into a bounded
//!   in-memory [`LogBuffer`] ring buffer for developer diagnostics; never
//!   writes to OS files or terminal.
//! - `fd_fdstat_get` (fd 1/2 ONLY): reports character device with write right.
//! - `args_sizes_get` / `args_get` / `environ_sizes_get` / `environ_get`:
//!   always empty (zero host arguments or environment variables exposed).
//! - `fd_prestat_get` / `fd_prestat_dir_name`: always `EBADF` (zero preopened
//!   directories).
//! - `sched_yield` / `poll_oneoff` (clock-only, capped): supports Go/TinyGo
//!   reactor scheduling without exposing OS I/O.
//! - `proc_exit`: cleanly traps the request without exiting the host process.
//! - All filesystem (`path_*`, `fd_open`, `fd_read`, `fd_seek`, ...) and
//!   socket (`sock_*`) calls are explicitly denied (`EACCES` / `EBADF` / `ENOSYS`).

use std::collections::VecDeque;

/// WASI `errno` codes used by the Micro-WASI shim.
pub mod errno {
    pub const SUCCESS: i32 = 0;
    pub const ACCES: i32 = 2;
    pub const BADF: i32 = 8;
    pub const FAULT: i32 = 21;
    pub const INVAL: i32 = 28;
    pub const NOSYS: i32 = 52;
    pub const SPIPE: i32 = 70;
}

/// WASI clock identifiers.
pub mod clock {
    pub const REALTIME: i32 = 0;
    pub const MONOTONIC: i32 = 1;
}

/// Clock quantization in nanoseconds (1 ms) to mitigate fine-grained timing
/// side channels while keeping wall-clock and elapsed timers useful.
pub const CLOCK_QUANTUM_NS: u64 = 1_000_000;

/// Maximum bytes filled in a single `random_get` call (1 MiB).
pub const MAX_RANDOM_BYTES: usize = 1024 * 1024;

/// Maximum iovec entries processed in a single `fd_write` call.
pub const MAX_IOVS: usize = 64;

/// Maximum bytes copied from a single iovec entry during `fd_write` (64 KiB).
pub const MAX_IOV_SLICE_BYTES: usize = 64 * 1024;

/// Maximum subscriptions accepted in a single `poll_oneoff` call.
pub const MAX_POLL_SUBSCRIPTIONS: usize = 16;

/// Denied WASI filesystem & socket import names and their constant errno codes.
pub const DENY_STUBS: &[(&str, i32)] = &[
    ("fd_prestat_get", errno::BADF),
    ("fd_prestat_dir_name", errno::BADF),
    ("fd_close", errno::BADF),
    ("fd_read", errno::BADF),
    ("fd_seek", errno::SPIPE),
    ("fd_filestat_get", errno::BADF),
    ("fd_fdstat_set_flags", errno::NOSYS),
    ("fd_sync", errno::SUCCESS),
    ("fd_readdir", errno::BADF),
    ("path_open", errno::ACCES),
    ("path_filestat_get", errno::ACCES),
    ("path_create_directory", errno::ACCES),
    ("path_unlink_file", errno::ACCES),
    ("path_remove_directory", errno::ACCES),
    ("path_rename", errno::ACCES),
    ("path_readlink", errno::ACCES),
    ("sock_accept", errno::NOSYS),
    ("sock_recv", errno::NOSYS),
    ("sock_send", errno::NOSYS),
    ("sock_shutdown", errno::NOSYS),
];

/// Maximum bytes accepted by `fd_write` within one plugin request (16 KiB).
pub const MAX_LOG_BYTES_PER_REQUEST: usize = 16 * 1024;

/// Maximum retained log lines in [`LogBuffer`].
pub const MAX_LOG_LINES: usize = 200;

/// Maximum byte length of a single retained log line.
pub const MAX_LOG_LINE_BYTES: usize = 1024;

/// Output stream of a captured Micro-WASI log entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogStream {
    Stdout,
    Stderr,
}

impl LogStream {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stdout => "stdout",
            Self::Stderr => "stderr",
        }
    }
}

/// One captured line written by a plugin to stdout (fd 1) or stderr (fd 2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogEntry {
    pub stream: LogStream,
    pub message: String,
}

/// Bounded in-memory ring buffer capturing plugin stdout/stderr diagnostic logs.
#[derive(Clone, Debug, Default)]
pub struct LogBuffer {
    entries: VecDeque<LogEntry>,
    pending_stdout: String,
    pending_stderr: String,
    request_bytes: usize,
}

impl LogBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Resets the per-request write quota at the start of a plugin request.
    pub fn begin_request(&mut self) {
        self.request_bytes = 0;
    }

    /// Appends raw bytes written to `stream`, enforcing per-request and total
    /// ring-buffer caps. Always reports the bytes as accepted to the guest so
    /// excessive logging silently truncates rather than crashing the plugin.
    pub fn push_bytes(&mut self, stream: LogStream, data: &[u8]) {
        if data.is_empty() || self.request_bytes >= MAX_LOG_BYTES_PER_REQUEST {
            return;
        }
        let allowed = (MAX_LOG_BYTES_PER_REQUEST - self.request_bytes).min(data.len());
        self.request_bytes += allowed;
        let text = String::from_utf8_lossy(&data[..allowed]);
        let mut completed = Vec::new();
        {
            let pending = match stream {
                LogStream::Stdout => &mut self.pending_stdout,
                LogStream::Stderr => &mut self.pending_stderr,
            };
            for ch in text.chars() {
                if ch == '\n' {
                    let line = std::mem::take(pending);
                    completed.push(line);
                } else if ch != '\r' && pending.len() + ch.len_utf8() <= MAX_LOG_LINE_BYTES {
                    pending.push(ch);
                }
            }
        }
        for line in completed {
            self.push_line(stream, line);
        }
    }

    /// Flushes any partial unterminated line at the end of a plugin request.
    pub fn flush(&mut self) {
        if !self.pending_stdout.is_empty() {
            let line = std::mem::take(&mut self.pending_stdout);
            self.push_line(LogStream::Stdout, line);
        }
        if !self.pending_stderr.is_empty() {
            let line = std::mem::take(&mut self.pending_stderr);
            self.push_line(LogStream::Stderr, line);
        }
    }

    fn push_line(&mut self, stream: LogStream, line: String) {
        if self.entries.len() >= MAX_LOG_LINES {
            self.entries.pop_front();
        }
        self.entries.push_back(LogEntry {
            stream,
            message: line,
        });
    }

    /// Drains and returns all completed log entries captured so far.
    pub fn drain(&mut self) -> Vec<LogEntry> {
        self.flush();
        self.entries.drain(..).collect()
    }
}

/// Quantizes a nanosecond timestamp down to [`CLOCK_QUANTUM_NS`] (1 ms).
pub fn quantize_ns(ns: u64) -> u64 {
    (ns / CLOCK_QUANTUM_NS) * CLOCK_QUANTUM_NS
}

/// Builds the 24-byte `wasi_fdstat_t` structure for stdout/stderr (character
/// device with `RIGHT_FD_WRITE` only).
pub fn stdio_fdstat_bytes() -> [u8; 24] {
    let mut buf = [0u8; 24];
    // fs_filetype: CHARACTER_DEVICE (2)
    buf[0] = 2;
    // fs_flags: 0 (u16 at offset 2)
    // fs_rights_base: RIGHT_FD_WRITE (1 << 6 = 64) at offset 8
    buf[8..16].copy_from_slice(&64u64.to_le_bytes());
    // fs_rights_inheriting: 0 at offset 16
    buf
}

/// Maps stdout/stderr file descriptors to [`LogStream`].
pub fn stdio_stream(fd: i32) -> Option<LogStream> {
    match fd {
        1 => Some(LogStream::Stdout),
        2 => Some(LogStream::Stderr),
        _ => None,
    }
}

/// Parses an array of 8-byte WASI `ciovec` entries into `(ptr, len)` pairs.
pub fn parse_iovecs(iov_bytes: &[u8]) -> impl Iterator<Item = (u32, u32)> + '_ {
    iov_bytes.as_chunks::<8>().0.iter().map(|chunk| {
        let ptr = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
        let len = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        (ptr, len)
    })
}

/// Validates and decodes clock-only WASI `poll_oneoff` subscriptions (48 bytes
/// each), producing the corresponding 32-byte event records and the maximum
/// requested wait duration in nanoseconds.
pub fn parse_poll_subscriptions(
    subs: &[u8],
    now_mono: u64,
    now_real: u64,
) -> Result<(Vec<u8>, u64), i32> {
    let count = subs.len() / 48;
    let mut events = vec![0u8; count * 32];
    let mut max_wait_ns = 0u64;
    for (idx, sub) in subs.as_chunks::<48>().0.iter().enumerate() {
        let userdata = &sub[0..8];
        let tag = sub[8];
        if tag != 0 {
            return Err(errno::NOSYS);
        }
        let clock_id = i32::from_le_bytes([sub[16], sub[17], sub[18], sub[19]]);
        let timeout_ns = u64::from_le_bytes([
            sub[24], sub[25], sub[26], sub[27], sub[28], sub[29], sub[30], sub[31],
        ]);
        let flags = u16::from_le_bytes([sub[40], sub[41]]);
        let wait_ns = if flags & 1 != 0 {
            let now = match clock_id {
                clock::REALTIME => now_real,
                clock::MONOTONIC => now_mono,
                _ => return Err(errno::INVAL),
            };
            timeout_ns.saturating_sub(now)
        } else {
            timeout_ns
        };
        max_wait_ns = max_wait_ns.max(wait_ns);
        events[idx * 32..idx * 32 + 8].copy_from_slice(userdata);
    }
    Ok((events, max_wait_ns))
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[test]
    fn log_buffer_captures_lines_and_enforces_bounds() {
        let mut logs = LogBuffer::new();
        logs.begin_request();
        logs.push_bytes(LogStream::Stderr, b"hello ");
        logs.push_bytes(LogStream::Stderr, b"world\nsecond line");
        logs.push_bytes(LogStream::Stdout, b"out line\n");
        let drained = logs.drain();
        assert_eq!(
            drained,
            vec![
                LogEntry {
                    stream: LogStream::Stderr,
                    message: "hello world".into()
                },
                LogEntry {
                    stream: LogStream::Stdout,
                    message: "out line".into()
                },
                LogEntry {
                    stream: LogStream::Stderr,
                    message: "second line".into()
                },
            ]
        );
    }

    #[test]
    fn log_buffer_caps_per_request_flood() {
        let mut logs = LogBuffer::new();
        logs.begin_request();
        let big = vec![b'a'; MAX_LOG_BYTES_PER_REQUEST * 4];
        logs.push_bytes(LogStream::Stderr, &big);
        let drained = logs.drain();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].message.len(), MAX_LOG_LINE_BYTES);
    }

    #[test]
    fn log_buffer_handles_crlf_empty_ring_eviction_and_request_reset() {
        let mut logs = LogBuffer::new();
        logs.begin_request();
        logs.push_bytes(LogStream::Stdout, b"");
        logs.push_bytes(LogStream::Stdout, b"line1\r\nline2\r\n");
        logs.push_bytes(LogStream::Stdout, b"partial-out");
        logs.flush();
        // Flushing again when empty is a no-op.
        logs.flush();
        let drained = logs.drain();
        assert_eq!(
            drained,
            vec![
                LogEntry {
                    stream: LogStream::Stdout,
                    message: "line1".into()
                },
                LogEntry {
                    stream: LogStream::Stdout,
                    message: "line2".into()
                },
                LogEntry {
                    stream: LogStream::Stdout,
                    message: "partial-out".into()
                },
            ]
        );

        // Ring buffer evicts oldest lines beyond MAX_LOG_LINES.
        logs.begin_request();
        for i in 0..(MAX_LOG_LINES + 15) {
            logs.push_bytes(LogStream::Stdout, format!("L{i}\n").as_bytes());
        }
        let ring = logs.drain();
        assert_eq!(ring.len(), MAX_LOG_LINES);
        assert_eq!(ring.first().unwrap().message, "L15");
        assert_eq!(
            ring.last().unwrap().message,
            format!("L{}", MAX_LOG_LINES + 14)
        );

        // Per-request quota resets on begin_request().
        logs.begin_request();
        let cap_fill = vec![b'x'; MAX_LOG_BYTES_PER_REQUEST];
        logs.push_bytes(LogStream::Stdout, &cap_fill);
        logs.push_bytes(LogStream::Stdout, b"dropped\n");
        assert_eq!(logs.drain().len(), 1);
        logs.begin_request();
        logs.push_bytes(LogStream::Stdout, b"accepted\n");
        assert_eq!(
            logs.drain(),
            vec![LogEntry {
                stream: LogStream::Stdout,
                message: "accepted".into()
            }]
        );
    }

    #[test]
    fn log_buffer_respects_utf8_boundary_at_max_line_bytes() {
        let mut logs = LogBuffer::new();
        logs.begin_request();
        let mut line = vec![b'a'; MAX_LOG_LINE_BYTES - 1];
        // 3-byte UTF-8 character would exceed MAX_LOG_LINE_BYTES if appended.
        line.extend_from_slice("あ".as_bytes());
        line.push(b'\n');
        logs.push_bytes(LogStream::Stderr, &line);
        let drained = logs.drain();
        assert_eq!(drained.len(), 1);
        assert_eq!(drained[0].message.len(), MAX_LOG_LINE_BYTES - 1);
    }

    #[rstest]
    #[case(LogStream::Stdout, "stdout")]
    #[case(LogStream::Stderr, "stderr")]
    fn log_stream_as_str(#[case] stream: LogStream, #[case] expected: &str) {
        assert_eq!(stream.as_str(), expected);
    }

    #[rstest]
    #[case(0, 0)]
    #[case(500, 0)]
    #[case(CLOCK_QUANTUM_NS - 1, 0)]
    #[case(CLOCK_QUANTUM_NS, CLOCK_QUANTUM_NS)]
    #[case(1_999_999, 1_000_000)]
    #[case(2_000_000, 2_000_000)]
    #[case(u64::MAX, (u64::MAX / CLOCK_QUANTUM_NS) * CLOCK_QUANTUM_NS)]
    fn quantizes_clocks_to_one_millisecond(#[case] input: u64, #[case] expected: u64) {
        assert_eq!(quantize_ns(input), expected);
    }

    #[test]
    fn stdio_fdstat_and_stream_mapping() {
        let stat = stdio_fdstat_bytes();
        assert_eq!(stat.len(), 24);
        assert_eq!(stat[0], 2); // CHARACTER_DEVICE
        assert_eq!(&stat[1..8], &[0u8; 7]);
        assert_eq!(&stat[8..16], &64u64.to_le_bytes()); // RIGHT_FD_WRITE
        assert_eq!(&stat[16..24], &[0u8; 8]);

        assert_eq!(stdio_stream(1), Some(LogStream::Stdout));
        assert_eq!(stdio_stream(2), Some(LogStream::Stderr));
        assert_eq!(stdio_stream(0), None);
        assert_eq!(stdio_stream(3), None);
        assert_eq!(stdio_stream(-1), None);
    }

    #[test]
    fn parse_iovecs_handles_empty_multiple_and_trailing_bytes() {
        assert_eq!(parse_iovecs(&[]).collect::<Vec<_>>(), vec![]);

        let mut buf = Vec::new();
        buf.extend_from_slice(&100u32.to_le_bytes());
        buf.extend_from_slice(&12u32.to_le_bytes());
        buf.extend_from_slice(&u32::MAX.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        // Partial trailing chunk (< 8 bytes) is ignored safely.
        buf.extend_from_slice(&[0xAA, 0xBB, 0xCC]);

        assert_eq!(
            parse_iovecs(&buf).collect::<Vec<_>>(),
            vec![(100, 12), (u32::MAX, 0)]
        );
    }

    fn make_poll_sub(
        userdata: u64,
        tag: u8,
        clock_id: i32,
        timeout_ns: u64,
        flags: u16,
    ) -> [u8; 48] {
        let mut sub = [0u8; 48];
        sub[0..8].copy_from_slice(&userdata.to_le_bytes());
        sub[8] = tag;
        sub[16..20].copy_from_slice(&clock_id.to_le_bytes());
        sub[24..32].copy_from_slice(&timeout_ns.to_le_bytes());
        sub[40..42].copy_from_slice(&flags.to_le_bytes());
        sub
    }

    #[test]
    fn parse_poll_subscriptions_handles_clocks_and_rejects_invalid() {
        // Empty subscriptions.
        let (events, wait) = parse_poll_subscriptions(&[], 1000, 2000).unwrap();
        assert!(events.is_empty());
        assert_eq!(wait, 0);

        // Relative + absolute MONOTONIC (future) + absolute REALTIME (past -> saturates to 0).
        let mut subs = Vec::new();
        subs.extend_from_slice(&make_poll_sub(0x11, 0, clock::MONOTONIC, 500, 0));
        subs.extend_from_slice(&make_poll_sub(0x22, 0, clock::MONOTONIC, 5_000, 1));
        subs.extend_from_slice(&make_poll_sub(0x33, 0, clock::REALTIME, 1_000, 1));
        let (events, wait) = parse_poll_subscriptions(&subs, 2_000, 9_000).unwrap();
        assert_eq!(wait, 3_000);
        assert_eq!(events.len(), 3 * 32);
        assert_eq!(&events[0..8], &0x11u64.to_le_bytes());
        assert_eq!(&events[32..40], &0x22u64.to_le_bytes());
        assert_eq!(&events[64..72], &0x33u64.to_le_bytes());

        // Absolute REALTIME in future.
        let sub_real = make_poll_sub(0x44, 0, clock::REALTIME, 12_000, 1);
        let (_, wait_real) = parse_poll_subscriptions(&sub_real, 2_000, 9_000).unwrap();
        assert_eq!(wait_real, 3_000);

        // Non-clock subscription tag rejected with NOSYS.
        let non_clock = make_poll_sub(1, 1, clock::MONOTONIC, 0, 0);
        assert_eq!(
            parse_poll_subscriptions(&non_clock, 0, 0).unwrap_err(),
            errno::NOSYS
        );

        // Invalid clock id in absolute mode rejected with INVAL.
        let bad_clock = make_poll_sub(2, 0, 99, 100, 1);
        assert_eq!(
            parse_poll_subscriptions(&bad_clock, 0, 0).unwrap_err(),
            errno::INVAL
        );
    }

    #[cfg(all(feature = "native-runtime", not(target_arch = "wasm32")))]
    mod native_bounds {
        use std::time::Duration;

        use serde_json::Value;

        use super::*;
        use crate::PluginError;
        use crate::capability::Grants;
        use crate::dispatch::Services;
        use crate::native::{Instance, Runtime};

        const WASI_MANIFEST: &str = r#"{\"id\": \"org.example.wasitest\", \"name\": \"WasiTest\", \"version\": \"1.0.0\", \"publisher\": \"Example\", \"format\": 1, \"capabilities\": []}"#;

        #[derive(Default)]
        struct NoopServices;

        impl Services for NoopServices {
            fn engine(&mut self, _: &str, _: &Value) -> Result<Value, PluginError> {
                Ok(Value::Null)
            }
            fn fetch(&mut self, _: &Value) -> Result<Value, PluginError> {
                Ok(Value::Null)
            }
            fn notify(&mut self, _: &str, _: &Value) -> Result<Value, PluginError> {
                Ok(Value::Null)
            }
        }

        /// Builds a tiny inline WAT plugin with custom WASI imports and a handler
        /// that writes `{"result":"XX"}` (two-digit decimal errno) into linear memory.
        fn wasi_rc_plugin(imports: &str, body: &str) -> Vec<u8> {
            wat::parse_str(format!(
                r#"(module
                  {imports}
                  (memory (export "memory") 1)
                  (data (i32.const 2048) "{{\"result\":\"00\"}}")
                  (func (export "refmd_alloc") (param $size i32) (result i32)
                    i32.const 4096)
                  (func (export "refmd_dealloc") (param i32 i32))
                  (func (export "refmd_handle") (param $p i32) (param $l i32) (result i64)
                    (local $rc i32)
                    {body}
                    local.set $rc
                    (i32.store8 (i32.const 2059) (i32.add (i32.const 48) (i32.div_u (local.get $rc) (i32.const 10))))
                    (i32.store8 (i32.const 2060) (i32.add (i32.const 48) (i32.rem_u (local.get $rc) (i32.const 10))))
                    (i64.or
                      (i64.shl (i64.const 2048) (i64.const 32))
                      (i64.const 15)))
                  (@custom "refmd-plugin" "{WASI_MANIFEST}"))"#
            ))
            .unwrap()
        }

        fn run_rc(imports: &str, body: &str) -> i32 {
            let runtime = Runtime::new().unwrap();
            let plugin = runtime.load(&wasi_rc_plugin(imports, body)).unwrap();
            let mut instance =
                Instance::new(&runtime, &plugin, Grants::default(), NoopServices).unwrap();
            let out = instance
                .request("test", Value::Null, vec![], Duration::from_secs(2))
                .unwrap();
            out.as_str().unwrap().parse::<i32>().unwrap()
        }

        #[rstest]
        #[case::ptr_u32_max(u32::MAX as i32, 16, errno::FAULT)]
        #[case::ptr_plus_len_past_memory(65530, 16, errno::FAULT)]
        #[case::len_exceeds_max_random(0, (MAX_RANDOM_BYTES + 1) as i32, errno::INVAL)]
        #[case::valid_small_random(1024, 32, errno::SUCCESS)]
        fn random_get_enforces_memory_and_size_bounds(
            #[case] ptr: i32,
            #[case] len: i32,
            #[case] expected: i32,
        ) {
            let rc = run_rc(
                r#"(import "wasi_snapshot_preview1" "random_get" (func $rg (param i32 i32) (result i32)))"#,
                &format!("i32.const {ptr}\n i32.const {len}\n call $rg"),
            );
            assert_eq!(rc, expected);
        }

        #[rstest]
        #[case::bad_fd(3, 1024, 1, 1040, errno::BADF)]
        #[case::stdin_denied(0, 1024, 1, 1040, errno::BADF)]
        #[case::iovs_ptr_oob(1, u32::MAX as i32, 1, 1040, errno::FAULT)]
        #[case::iovs_ptr_crosses_page(1, 65532, 1, 1040, errno::FAULT)]
        fn fd_write_rejects_invalid_fd_and_oob_pointers(
            #[case] fd: i32,
            #[case] iovs_ptr: i32,
            #[case] iovs_len: i32,
            #[case] nwritten: i32,
            #[case] expected: i32,
        ) {
            let rc = run_rc(
                r#"(import "wasi_snapshot_preview1" "fd_write" (func $fw (param i32 i32 i32 i32) (result i32)))"#,
                &format!(
                    "i32.const {fd}\n i32.const {iovs_ptr}\n i32.const {iovs_len}\n i32.const {nwritten}\n call $fw"
                ),
            );
            assert_eq!(rc, expected);
        }

        #[test]
        fn fd_write_rejects_oob_iov_slice_pointer() {
            // Write a ciovec at offset 1024 pointing to ptr=65530, len=16 (past 1-page memory).
            let rc = run_rc(
                r#"(import "wasi_snapshot_preview1" "fd_write" (func $fw (param i32 i32 i32 i32) (result i32)))"#,
                r#"
                  (i32.store (i32.const 1024) (i32.const 65530))
                  (i32.store (i32.const 1028) (i32.const 16))
                  (call $fw (i32.const 1) (i32.const 1024) (i32.const 1) (i32.const 1040))
                "#,
            );
            assert_eq!(rc, errno::FAULT);
        }

        #[rstest]
        #[case::realtime_ok(clock::REALTIME, 1024, errno::SUCCESS)]
        #[case::monotonic_ok(clock::MONOTONIC, 1024, errno::SUCCESS)]
        #[case::invalid_clock(99, 1024, errno::INVAL)]
        #[case::oob_out_ptr(clock::MONOTONIC, 65532, errno::FAULT)]
        fn clock_time_and_res_enforce_clock_id_and_bounds(
            #[case] clock_id: i32,
            #[case] out_ptr: i32,
            #[case] expected: i32,
        ) {
            let rc_time = run_rc(
                r#"(import "wasi_snapshot_preview1" "clock_time_get" (func $ct (param i32 i64 i32) (result i32)))"#,
                &format!("i32.const {clock_id}\n i64.const 0\n i32.const {out_ptr}\n call $ct"),
            );
            assert_eq!(rc_time, expected);

            let rc_res = run_rc(
                r#"(import "wasi_snapshot_preview1" "clock_res_get" (func $cr (param i32 i32) (result i32)))"#,
                &format!("i32.const {clock_id}\n i32.const {out_ptr}\n call $cr"),
            );
            assert_eq!(rc_res, expected);
        }

        #[test]
        fn args_and_environ_sizes_are_always_zero_and_bounds_checked() {
            // Verify environ_sizes_get writes (0, 0) and fails with FAULT on OOB pointer.
            let rc_ok = run_rc(
                r#"(import "wasi_snapshot_preview1" "environ_sizes_get" (func $es (param i32 i32) (result i32)))"#,
                r#"
                  (i32.store (i32.const 1024) (i32.const 99))
                  (i32.store (i32.const 1028) (i32.const 99))
                  (drop (call $es (i32.const 1024) (i32.const 1028)))
                  (i32.add (i32.load (i32.const 1024)) (i32.load (i32.const 1028)))
                "#,
            );
            assert_eq!(rc_ok, 0);

            let rc_oob = run_rc(
                r#"(import "wasi_snapshot_preview1" "args_sizes_get" (func $as (param i32 i32) (result i32)))"#,
                "i32.const 65534\n i32.const 1028\n call $as",
            );
            assert_eq!(rc_oob, errno::FAULT);
        }

        #[test]
        fn proc_exit_traps_cleanly_without_exiting_host() {
            let runtime = Runtime::new().unwrap();
            let bytes = wat::parse_str(format!(
                r#"(module
                  (import "wasi_snapshot_preview1" "proc_exit" (func $exit (param i32)))
                  (memory (export "memory") 1)
                  (func (export "refmd_alloc") (param i32) (result i32) i32.const 1024)
                  (func (export "refmd_dealloc") (param i32 i32))
                  (func (export "refmd_handle") (param i32 i32) (result i64)
                    i32.const 42
                    call $exit
                    i64.const 0)
                  (@custom "refmd-plugin" "{WASI_MANIFEST}"))"#
            ))
            .unwrap();
            let plugin = runtime.load(&bytes).unwrap();
            let mut instance =
                Instance::new(&runtime, &plugin, Grants::default(), NoopServices).unwrap();
            let err = instance
                .request("test", Value::Null, vec![], Duration::from_secs(2))
                .unwrap_err();
            assert!(
                err.message.contains("42") || err.code == "failed",
                "unexpected error: {err:?}"
            );
        }

        #[test]
        fn denied_fs_and_socket_stubs_return_expected_errnos() {
            let rc_prestat = run_rc(
                r#"(import "wasi_snapshot_preview1" "fd_prestat_get" (func $fp (param i32 i32) (result i32)))"#,
                "i32.const 3\n i32.const 1024\n call $fp",
            );
            assert_eq!(rc_prestat, errno::BADF);

            let rc_path = run_rc(
                r#"(import "wasi_snapshot_preview1" "path_unlink_file" (func $pu (param i32 i32 i32) (result i32)))"#,
                "i32.const 3\n i32.const 1024\n i32.const 4\n call $pu",
            );
            assert_eq!(rc_path, errno::ACCES);

            let rc_sock = run_rc(
                r#"(import "wasi_snapshot_preview1" "sock_shutdown" (func $ss (param i32 i32) (result i32)))"#,
                "i32.const 3\n i32.const 1\n call $ss",
            );
            assert_eq!(rc_sock, errno::NOSYS);
        }

        #[test]
        fn unknown_host_import_is_rejected() {
            let runtime = Runtime::new().unwrap();
            let bytes = wat::parse_str(format!(
                r#"(module
                  (import "evil_host" "shell_exec" (func $exec (param i32)))
                  (memory (export "memory") 1)
                  (func (export "refmd_alloc") (param i32) (result i32) i32.const 1024)
                  (func (export "refmd_dealloc") (param i32 i32))
                  (func (export "refmd_handle") (param i32 i32) (result i64) i64.const 0)
                  (@custom "refmd-plugin" "{WASI_MANIFEST}"))"#
            ))
            .unwrap();
            let plugin = runtime.load(&bytes).unwrap();
            let res = Instance::new(&runtime, &plugin, Grants::default(), NoopServices);
            assert!(
                res.is_err(),
                "unknown host import must be rejected at link time"
            );
        }
    }
}
