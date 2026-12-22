//! Preparing a module for the browser's WebAssembly engine (docs/plugins.md,
//! section 7). A browser offers no memory limit of its own for an instance, so
//! the module's memory is given a declared maximum of at most
//! [`MEMORY_PAGES`], which the browser enforces when the plugin grows it.
//! Imports other than the host function fail when the module is
//! instantiated, as nothing else is provided.

use crate::PluginError;

/// The bytes of data the channel between the page and a plugin worker
/// carries at once, after its header (`worker`).
pub const CHANNEL_DATA: usize = 1 << 20;
/// The length of the channel's header: three 32-bit integers.
pub const CHANNEL_HEADER: usize = 12;

/// The memory limit of an instance, in pages of 64 KiB: 256 MiB.
pub const MEMORY_PAGES: u64 = 4096;

const MEMORY_SECTION: u8 = 5;

/// Returns the module with its memory's maximum lowered to at most
/// [`MEMORY_PAGES`]. A module must define exactly one 32-bit, unshared memory
/// whose initial size is within the limit.
pub fn limit_memory(module: &[u8]) -> Result<Vec<u8>, PluginError> {
    if module.len() < 8 || &module[..4] != b"\0asm" {
        return Err(PluginError::invalid("not a WebAssembly module"));
    }
    let mut output = module[..8].to_vec();
    let mut position = 8;
    let mut memories = 0;
    while position < module.len() {
        let id = module[position];
        let mut reader = Reader {
            bytes: module,
            position: position + 1,
        };
        let size = reader.leb()? as usize;
        let start = reader.position;
        let end = start
            .checked_add(size)
            .filter(|end| *end <= module.len())
            .ok_or_else(|| PluginError::invalid("truncated section"))?;
        if id == MEMORY_SECTION {
            let contents = limited_memories(&module[start..end])?;
            memories += 1;
            output.push(MEMORY_SECTION);
            write_leb(&mut output, contents.len() as u64);
            output.extend_from_slice(&contents);
        } else {
            output.extend_from_slice(&module[position..end]);
        }
        position = end;
    }
    if memories != 1 {
        return Err(PluginError::invalid("the module must define its memory"));
    }
    Ok(output)
}

/// The contents of a memory section with its one memory limited.
fn limited_memories(section: &[u8]) -> Result<Vec<u8>, PluginError> {
    let mut reader = Reader {
        bytes: section,
        position: 0,
    };
    if reader.leb()? != 1 {
        return Err(PluginError::invalid("the module must define one memory"));
    }
    let flags = reader.byte()?;
    // Bit 0: a maximum follows; bit 1: shared; bit 2: 64-bit; bit 3: a
    // custom page size.
    if flags & !1 != 0 {
        return Err(PluginError::invalid(
            "the memory must be 32-bit and unshared",
        ));
    }
    let initial = reader.leb()?;
    let declared = if flags & 1 == 1 {
        Some(reader.leb()?)
    } else {
        None
    };
    if reader.position != section.len() {
        return Err(PluginError::invalid("malformed memory section"));
    }
    if initial > MEMORY_PAGES {
        return Err(PluginError::limit("the memory starts larger than 256 MiB"));
    }
    let maximum = declared.unwrap_or(MEMORY_PAGES).min(MEMORY_PAGES);
    let mut contents = vec![1, 1];
    write_leb(&mut contents, initial);
    write_leb(&mut contents, maximum);
    Ok(contents)
}

struct Reader<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl Reader<'_> {
    fn byte(&mut self) -> Result<u8, PluginError> {
        let byte = *self
            .bytes
            .get(self.position)
            .ok_or_else(|| PluginError::invalid("truncated module"))?;
        self.position += 1;
        Ok(byte)
    }

    /// An unsigned LEB128 number of at most 64 bits.
    fn leb(&mut self) -> Result<u64, PluginError> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let byte = self.byte()?;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        Err(PluginError::invalid("malformed number"))
    }
}

fn write_leb(output: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            output.push(byte);
            return;
        }
        output.push(byte | 0x80);
    }
}

/// The idle wall-clock time of one request without progress heartbeats,
/// host calls included, in milliseconds (section 7).
pub const REQUEST_DEADLINE: f64 = 60_000.;

/// The absolute wall-clock cap for a long-running request that actively
/// reports progress via `progress.set`, in milliseconds (30 minutes).
pub const MAX_PROGRESS_DEADLINE: f64 = 1_800_000.;

/// The wall-clock deadline of one request, which host calls that pause its
/// CPU time limit are checked against.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HostBudget {
    started: f64,
    last_progress: f64,
}

impl HostBudget {
    /// The budget of a request that begins at `now`, in milliseconds.
    pub fn begin(now: f64) -> Self {
        Self {
            started: now,
            last_progress: now,
        }
    }

    /// Extends the idle wall-clock deadline when a plugin reports live progress
    /// via `progress.set`, up to [`MAX_PROGRESS_DEADLINE`] from request start.
    pub fn note_progress(&mut self, now: f64) {
        self.last_progress = now;
    }

    /// Admits a host call made at `now`, refusing it once the request has
    /// run too long without progress or exceeded the hard cap, which ends
    /// the plugin's instance.
    pub fn admit(&mut self, now: f64) -> Result<(), PluginError> {
        if now - self.last_progress > REQUEST_DEADLINE {
            return Err(PluginError::limit("the request ran longer than a minute"));
        }
        if now - self.started > MAX_PROGRESS_DEADLINE {
            return Err(PluginError::limit(
                "the request exceeded the maximum progress deadline",
            ));
        }
        Ok(())
    }
}

/// Whether the browser followed a redirect from `requested` to a different
/// network origin (`final_url`), whose response must be withheld until that
/// origin is explicitly granted.
pub fn redirected_away(requested: &str, final_url: &str) -> bool {
    !final_url.is_empty()
        && crate::capability::Capability::network_for(requested)
            != crate::capability::Capability::network_for(final_url)
}

#[cfg(test)]
mod tests {
    use super::{HostBudget, MAX_PROGRESS_DEADLINE, REQUEST_DEADLINE};

    #[test]
    fn requests_have_a_wall_clock_deadline() {
        let mut budget = HostBudget::begin(1_000.);
        budget.admit(1_000. + REQUEST_DEADLINE).unwrap();
        assert_eq!(
            budget.admit(1_001. + REQUEST_DEADLINE).unwrap_err().code,
            "limit"
        );
    }

    #[test]
    fn progress_heartbeats_extend_idle_deadline_up_to_hard_cap() {
        let mut budget = HostBudget::begin(1_000.);
        budget.note_progress(1_000. + 50_000.);
        // Still within 60 s of the last progress heartbeat even though >60 s since start.
        budget.admit(1_000. + 90_000.).unwrap();
        // Past 60 s without a new progress heartbeat -> rejected.
        assert_eq!(
            budget
                .admit(1_000. + 50_000. + REQUEST_DEADLINE + 1.)
                .unwrap_err()
                .code,
            "limit"
        );
        // Even with fresh progress heartbeats, the hard cap is enforced.
        budget.note_progress(1_000. + MAX_PROGRESS_DEADLINE);
        budget.admit(1_000. + MAX_PROGRESS_DEADLINE).unwrap();
        assert_eq!(
            budget
                .admit(1_000. + MAX_PROGRESS_DEADLINE + 1.)
                .unwrap_err()
                .code,
            "limit"
        );
    }

    #[test]
    fn instances_end_past_the_host_call_cap() {
        use crate::PluginError;
        use crate::capability::Grants;
        use crate::dispatch::{Dispatcher, MAX_CALLS_PER_REQUEST, Services};
        use serde_json::Value;

        struct Clock;
        impl Services for Clock {
            fn engine(&mut self, _: &str, _: &Value) -> Result<Value, PluginError> {
                unreachable!()
            }
            fn fetch(&mut self, _: &Value) -> Result<Value, PluginError> {
                unreachable!()
            }
            fn notify(&mut self, _: &str, _: &Value) -> Result<Value, PluginError> {
                unreachable!()
            }
        }
        let mut dispatcher = Dispatcher::new("org.example.clock", Grants::default());
        dispatcher.begin("render", &Value::Null, Vec::new());
        let call = br#"{"method":"time.now","params":{}}"#;
        for _ in 0..MAX_CALLS_PER_REQUEST {
            dispatcher.handle(&mut Clock, call);
        }
        assert!(!dispatcher.exhausted());
        dispatcher.handle(&mut Clock, call);
        assert!(dispatcher.exhausted());
        dispatcher.begin("render", &Value::Null, Vec::new());
        assert!(!dispatcher.exhausted());
    }

    use super::*;

    fn memory_of(module: &[u8]) -> (u64, Option<u64>) {
        for payload in wasmparser::Parser::new(0).parse_all(module) {
            if let wasmparser::Payload::MemorySection(reader) = payload.unwrap() {
                let memory = reader.into_iter().next().unwrap().unwrap();
                return (memory.initial, memory.maximum);
            }
        }
        panic!("no memory");
    }

    #[test]
    fn memories_get_a_maximum_within_the_limit() {
        let unbounded = wat::parse_str(
            r#"(module (memory (export "memory") 17) (func (export "f") (result i32) i32.const 1))"#,
        )
        .unwrap();
        let limited = limit_memory(&unbounded).unwrap();
        assert_eq!(memory_of(&limited), (17, Some(MEMORY_PAGES)));
        // The rewritten module still compiles.
        wasmtime::Module::new(&wasmtime::Engine::default(), &limited).unwrap();

        let larger = wat::parse_str(r#"(module (memory 1 100000))"#).unwrap();
        assert_eq!(
            memory_of(&limit_memory(&larger).unwrap()),
            (1, Some(MEMORY_PAGES))
        );
        let smaller = wat::parse_str(r#"(module (memory 1 2))"#).unwrap();
        assert_eq!(memory_of(&limit_memory(&smaller).unwrap()), (1, Some(2)));
    }

    #[test]
    fn modules_without_their_own_bounded_memory_are_refused() {
        let imported = wat::parse_str(r#"(module (import "env" "memory" (memory 1)))"#).unwrap();
        assert!(limit_memory(&imported).is_err());
        let none = wat::parse_str(r#"(module)"#).unwrap();
        assert!(limit_memory(&none).is_err());
        let huge = wat::parse_str(r#"(module (memory 5000))"#).unwrap();
        assert_eq!(limit_memory(&huge).unwrap_err().code, "limit");
        let shared = wat::parse_str(r#"(module (memory 1 2 shared))"#).unwrap();
        assert!(limit_memory(&shared).is_err());
        assert!(limit_memory(b"not wasm").is_err());
    }

    #[test]
    fn custom_sections_and_code_survive() {
        let module = wat::parse_str(
            r#"(module (memory (export "memory") 1) (@custom "refmd-plugin" "{}")
                (func (export "f") (result i32) i32.const 7))"#,
        )
        .unwrap();
        let limited = limit_memory(&module).unwrap();
        assert_eq!(limited.len(), module.len() + 2);
        assert!(
            limited
                .windows(b"refmd-plugin".len())
                .any(|window| window == b"refmd-plugin")
        );
    }
}
