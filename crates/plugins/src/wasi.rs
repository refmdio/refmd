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
    fn quantizes_clocks_to_one_millisecond() {
        assert_eq!(quantize_ns(1_999_999), 1_000_000);
        assert_eq!(quantize_ns(2_000_000), 2_000_000);
        assert_eq!(quantize_ns(500), 0);
    }
}
