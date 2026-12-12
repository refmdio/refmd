//! Wasmtime linker bindings for RefMD's Micro-WASI (`wasi_snapshot_preview1`)
//! safe subset.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use wasmtime::{Caller, Extern, Linker, Memory};

use crate::PluginError;
use crate::wasi::{
    CLOCK_QUANTUM_NS, LogStream, MAX_IOVS, MAX_RANDOM_BYTES, clock, errno, quantize_ns,
    stdio_fdstat_bytes,
};

use super::State;

const MODULE: &str = "wasi_snapshot_preview1";
/// Maximum single `poll_oneoff` sleep slice (50 ms) so epoch interruption stays responsive.
const MAX_POLL_SLEEP: Duration = Duration::from_millis(50);

/// Registers the strictly sandboxed Micro-WASI imports on `linker`.
pub(super) fn add_to_linker<S: 'static>(linker: &mut Linker<State<S>>) -> Result<(), PluginError> {
    let err = |e: wasmtime::Error| PluginError::failed(e.to_string());

    // 1. OS CSPRNG (`random_get`).
    linker
        .func_wrap(
            MODULE,
            "random_get",
            |mut caller: Caller<'_, State<S>>, buf_ptr: i32, buf_len: i32| -> i32 {
                let len = buf_len as u32 as usize;
                if len > MAX_RANDOM_BYTES {
                    return errno::INVAL;
                }
                let Some(memory) = memory_of(&mut caller) else {
                    return errno::FAULT;
                };
                let mut bytes = vec![0u8; len];
                if getrandom::fill(&mut bytes).is_err() {
                    return errno::NOSYS;
                }
                if memory
                    .write(&mut caller, buf_ptr as u32 as usize, &bytes)
                    .is_err()
                {
                    return errno::FAULT;
                }
                errno::SUCCESS
            },
        )
        .map_err(err)?;

    // 2. Quantized clocks (`clock_time_get`, `clock_res_get`).
    linker
        .func_wrap(
            MODULE,
            "clock_time_get",
            |mut caller: Caller<'_, State<S>>,
             clock_id: i32,
             _precision: i64,
             time_out: i32|
             -> i32 {
                let ns = match clock_id {
                    clock::REALTIME => SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .unwrap_or_default()
                        .as_nanos() as u64,
                    clock::MONOTONIC => caller.data().started.elapsed().as_nanos() as u64,
                    _ => return errno::INVAL,
                };
                write_u64(&mut caller, time_out, quantize_ns(ns))
            },
        )
        .map_err(err)?;

    linker
        .func_wrap(
            MODULE,
            "clock_res_get",
            |mut caller: Caller<'_, State<S>>, clock_id: i32, res_out: i32| -> i32 {
                if !matches!(clock_id, clock::REALTIME | clock::MONOTONIC) {
                    return errno::INVAL;
                }
                write_u64(&mut caller, res_out, CLOCK_QUANTUM_NS)
            },
        )
        .map_err(err)?;

    // 3. Stdout/stderr diagnostic logging (`fd_write`, `fd_fdstat_get`).
    linker
        .func_wrap(
            MODULE,
            "fd_write",
            |mut caller: Caller<'_, State<S>>,
             fd: i32,
             iovs_ptr: i32,
             iovs_len: i32,
             nwritten_out: i32|
             -> i32 {
                let stream = match fd {
                    1 => LogStream::Stdout,
                    2 => LogStream::Stderr,
                    _ => return errno::BADF,
                };
                let count = (iovs_len as u32 as usize).min(MAX_IOVS);
                let Some(memory) = memory_of(&mut caller) else {
                    return errno::FAULT;
                };
                let mut iov_bytes = vec![0u8; count * 8];
                if memory
                    .read(&caller, iovs_ptr as u32 as usize, &mut iov_bytes)
                    .is_err()
                {
                    return errno::FAULT;
                }
                let mut total_written: u32 = 0;
                let mut collected = Vec::new();
                for chunk in iov_bytes.as_chunks::<8>().0 {
                    let ptr = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) as usize;
                    let len = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]) as usize;
                    if len == 0 {
                        continue;
                    }
                    // Cap single iovec copy to 64 KiB so a huge write cannot allocate unbounded memory.
                    let safe_len = len.min(64 * 1024);
                    let mut slice = vec![0u8; safe_len];
                    if memory.read(&caller, ptr, &mut slice).is_err() {
                        return errno::FAULT;
                    }
                    collected.extend_from_slice(&slice);
                    total_written = total_written.saturating_add(len as u32);
                }
                caller.data_mut().logs.push_bytes(stream, &collected);
                write_u32(&mut caller, nwritten_out, total_written)
            },
        )
        .map_err(err)?;

    linker
        .func_wrap(
            MODULE,
            "fd_fdstat_get",
            |mut caller: Caller<'_, State<S>>, fd: i32, stat_out: i32| -> i32 {
                if !matches!(fd, 1 | 2) {
                    return errno::BADF;
                }
                let Some(memory) = memory_of(&mut caller) else {
                    return errno::FAULT;
                };
                let stat = stdio_fdstat_bytes();
                if memory
                    .write(&mut caller, stat_out as u32 as usize, &stat)
                    .is_err()
                {
                    return errno::FAULT;
                }
                errno::SUCCESS
            },
        )
        .map_err(err)?;

    // 4. Empty argv / env (zero host information leakage).
    linker
        .func_wrap(
            MODULE,
            "args_sizes_get",
            |mut caller: Caller<'_, State<S>>, argc_out: i32, buf_size_out: i32| -> i32 {
                let rc = write_u32(&mut caller, argc_out, 0);
                if rc != errno::SUCCESS {
                    return rc;
                }
                write_u32(&mut caller, buf_size_out, 0)
            },
        )
        .map_err(err)?;
    linker
        .func_wrap(
            MODULE,
            "args_get",
            |_caller: Caller<'_, State<S>>, _argv: i32, _argv_buf: i32| -> i32 { errno::SUCCESS },
        )
        .map_err(err)?;
    linker
        .func_wrap(
            MODULE,
            "environ_sizes_get",
            |mut caller: Caller<'_, State<S>>, count_out: i32, buf_size_out: i32| -> i32 {
                let rc = write_u32(&mut caller, count_out, 0);
                if rc != errno::SUCCESS {
                    return rc;
                }
                write_u32(&mut caller, buf_size_out, 0)
            },
        )
        .map_err(err)?;
    linker
        .func_wrap(
            MODULE,
            "environ_get",
            |_caller: Caller<'_, State<S>>, _environ: i32, _environ_buf: i32| -> i32 {
                errno::SUCCESS
            },
        )
        .map_err(err)?;

    // 5. Process exit -> clean trap (never exits host process).
    linker
        .func_wrap(
            MODULE,
            "proc_exit",
            |_caller: Caller<'_, State<S>>, code: i32| -> wasmtime::Result<()> {
                Err(wasmtime::Error::msg(format!(
                    "plugin exited with status {code}"
                )))
            },
        )
        .map_err(err)?;

    // 6. Scheduler helpers (`sched_yield`, bounded clock-only `poll_oneoff`).
    linker
        .func_wrap(
            MODULE,
            "sched_yield",
            |_caller: Caller<'_, State<S>>| -> i32 { errno::SUCCESS },
        )
        .map_err(err)?;

    linker
        .func_wrap(
            MODULE,
            "poll_oneoff",
            |mut caller: Caller<'_, State<S>>,
             in_ptr: i32,
             out_ptr: i32,
             nsubscriptions: i32,
             nevents_out: i32|
             -> i32 {
                let count = nsubscriptions as u32 as usize;
                if count == 0 || count > 16 {
                    return errno::INVAL;
                }
                let Some(memory) = memory_of(&mut caller) else {
                    return errno::FAULT;
                };
                // Each WASI subscription is 48 bytes; each event is 32 bytes.
                let mut subs = vec![0u8; count * 48];
                if memory
                    .read(&caller, in_ptr as u32 as usize, &mut subs)
                    .is_err()
                {
                    return errno::FAULT;
                }
                let mut events = vec![0u8; count * 32];
                let mut max_wait = Duration::ZERO;
                let now_mono = caller.data().started.elapsed().as_nanos() as u64;
                let now_real = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos() as u64;

                for (idx, sub) in subs.as_chunks::<48>().0.iter().enumerate() {
                    let userdata = &sub[0..8];
                    let tag = sub[8];
                    if tag != 0 {
                        // Only clock subscriptions (tag 0) are permitted; no fd I/O polling.
                        return errno::NOSYS;
                    }
                    let clock_id = i32::from_le_bytes([sub[16], sub[17], sub[18], sub[19]]);
                    let timeout_ns = u64::from_le_bytes([
                        sub[24], sub[25], sub[26], sub[27], sub[28], sub[29], sub[30], sub[31],
                    ]);
                    let flags = u16::from_le_bytes([sub[40], sub[41]]);
                    let wait_ns = if flags & 1 != 0 {
                        // SUBSCRIPTION_CLOCK_ABSTIME
                        let now = match clock_id {
                            clock::REALTIME => now_real,
                            clock::MONOTONIC => now_mono,
                            _ => return errno::INVAL,
                        };
                        timeout_ns.saturating_sub(now)
                    } else {
                        timeout_ns
                    };
                    max_wait = max_wait.max(Duration::from_nanos(wait_ns).min(MAX_POLL_SLEEP));
                    let ev = &mut events[idx * 32..(idx + 1) * 32];
                    ev[0..8].copy_from_slice(userdata);
                    // error = SUCCESS (0), type = CLOCK (0)
                }

                if !max_wait.is_zero() {
                    let start = Instant::now();
                    std::thread::sleep(max_wait);
                    let _ = start;
                }
                if memory
                    .write(&mut caller, out_ptr as u32 as usize, &events)
                    .is_err()
                {
                    return errno::FAULT;
                }
                write_u32(&mut caller, nevents_out, count as u32)
            },
        )
        .map_err(err)?;

    // 7. Explicit deny stubs for filesystem & socket probes (100% closed FS & network).
    linker
        .func_wrap(
            MODULE,
            "fd_prestat_get",
            |_c: Caller<'_, State<S>>, _fd: i32, _buf: i32| -> i32 { errno::BADF },
        )
        .map_err(err)?;
    linker
        .func_wrap(
            MODULE,
            "fd_prestat_dir_name",
            |_c: Caller<'_, State<S>>, _fd: i32, _path: i32, _len: i32| -> i32 { errno::BADF },
        )
        .map_err(err)?;
    linker
        .func_wrap(
            MODULE,
            "fd_close",
            |_c: Caller<'_, State<S>>, _fd: i32| -> i32 { errno::BADF },
        )
        .map_err(err)?;
    linker
        .func_wrap(
            MODULE,
            "fd_read",
            |_c: Caller<'_, State<S>>, _fd: i32, _iovs: i32, _len: i32, _nread: i32| -> i32 {
                errno::BADF
            },
        )
        .map_err(err)?;
    linker
        .func_wrap(
            MODULE,
            "fd_seek",
            |_c: Caller<'_, State<S>>, _fd: i32, _offset: i64, _whence: i32, _new: i32| -> i32 {
                errno::SPIPE
            },
        )
        .map_err(err)?;
    linker
        .func_wrap(
            MODULE,
            "fd_filestat_get",
            |_c: Caller<'_, State<S>>, _fd: i32, _buf: i32| -> i32 { errno::BADF },
        )
        .map_err(err)?;
    linker
        .func_wrap(
            MODULE,
            "fd_fdstat_set_flags",
            |_c: Caller<'_, State<S>>, _fd: i32, _flags: i32| -> i32 { errno::NOSYS },
        )
        .map_err(err)?;
    linker
        .func_wrap(
            MODULE,
            "fd_sync",
            |_c: Caller<'_, State<S>>, _fd: i32| -> i32 { errno::SUCCESS },
        )
        .map_err(err)?;
    linker
        .func_wrap(
            MODULE,
            "fd_readdir",
            |_c: Caller<'_, State<S>>,
             _fd: i32,
             _buf: i32,
             _buf_len: i32,
             _cookie: i64,
             _bufused: i32|
             -> i32 { errno::BADF },
        )
        .map_err(err)?;
    linker
        .func_wrap(
            MODULE,
            "path_open",
            |_c: Caller<'_, State<S>>,
             _fd: i32,
             _dirflags: i32,
             _path: i32,
             _path_len: i32,
             _oflags: i32,
             _rights_base: i64,
             _rights_inh: i64,
             _fdflags: i32,
             _opened_fd: i32|
             -> i32 { errno::ACCES },
        )
        .map_err(err)?;
    linker
        .func_wrap(
            MODULE,
            "path_filestat_get",
            |_c: Caller<'_, State<S>>,
             _fd: i32,
             _flags: i32,
             _path: i32,
             _path_len: i32,
             _buf: i32|
             -> i32 { errno::ACCES },
        )
        .map_err(err)?;
    linker
        .func_wrap(
            MODULE,
            "path_create_directory",
            |_c: Caller<'_, State<S>>, _fd: i32, _path: i32, _len: i32| -> i32 { errno::ACCES },
        )
        .map_err(err)?;
    linker
        .func_wrap(
            MODULE,
            "path_unlink_file",
            |_c: Caller<'_, State<S>>, _fd: i32, _path: i32, _len: i32| -> i32 { errno::ACCES },
        )
        .map_err(err)?;
    linker
        .func_wrap(
            MODULE,
            "path_remove_directory",
            |_c: Caller<'_, State<S>>, _fd: i32, _path: i32, _len: i32| -> i32 { errno::ACCES },
        )
        .map_err(err)?;
    linker
        .func_wrap(
            MODULE,
            "path_rename",
            |_c: Caller<'_, State<S>>,
             _old_fd: i32,
             _old_path: i32,
             _old_len: i32,
             _new_fd: i32,
             _new_path: i32,
             _new_len: i32|
             -> i32 { errno::ACCES },
        )
        .map_err(err)?;
    linker
        .func_wrap(
            MODULE,
            "path_readlink",
            |_c: Caller<'_, State<S>>,
             _fd: i32,
             _path: i32,
             _path_len: i32,
             _buf: i32,
             _buf_len: i32,
             _bufused: i32|
             -> i32 { errno::ACCES },
        )
        .map_err(err)?;
    linker
        .func_wrap(
            MODULE,
            "sock_accept",
            |_c: Caller<'_, State<S>>, _fd: i32, _flags: i32, _out: i32| -> i32 { errno::NOSYS },
        )
        .map_err(err)?;
    linker
        .func_wrap(
            MODULE,
            "sock_recv",
            |_c: Caller<'_, State<S>>,
             _fd: i32,
             _ri: i32,
             _ri_len: i32,
             _ri_flags: i32,
             _ro_len: i32,
             _ro_flags: i32|
             -> i32 { errno::NOSYS },
        )
        .map_err(err)?;
    linker
        .func_wrap(
            MODULE,
            "sock_send",
            |_c: Caller<'_, State<S>>,
             _fd: i32,
             _si: i32,
             _si_len: i32,
             _si_flags: i32,
             _so_len: i32|
             -> i32 { errno::NOSYS },
        )
        .map_err(err)?;
    linker
        .func_wrap(
            MODULE,
            "sock_shutdown",
            |_c: Caller<'_, State<S>>, _fd: i32, _how: i32| -> i32 { errno::NOSYS },
        )
        .map_err(err)?;

    Ok(())
}

fn memory_of<S>(caller: &mut Caller<'_, State<S>>) -> Option<Memory> {
    match caller.get_export("memory") {
        Some(Extern::Memory(memory)) => Some(memory),
        _ => None,
    }
}

fn write_u32<S>(caller: &mut Caller<'_, State<S>>, ptr: i32, value: u32) -> i32 {
    let Some(memory) = memory_of(caller) else {
        return errno::FAULT;
    };
    if memory
        .write(caller, ptr as u32 as usize, &value.to_le_bytes())
        .is_err()
    {
        return errno::FAULT;
    }
    errno::SUCCESS
}

fn write_u64<S>(caller: &mut Caller<'_, State<S>>, ptr: i32, value: u64) -> i32 {
    let Some(memory) = memory_of(caller) else {
        return errno::FAULT;
    };
    if memory
        .write(caller, ptr as u32 as usize, &value.to_le_bytes())
        .is_err()
    {
        return errno::FAULT;
    }
    errno::SUCCESS
}
