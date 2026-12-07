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

/// The wall-clock time of one request, host calls included, in
/// milliseconds (section 7).
pub const REQUEST_DEADLINE: f64 = 60_000.;
/// The time a network request may take, in milliseconds.
pub const FETCH_TIMEOUT: u32 = 30_000;

/// The wall-clock deadline of one request, which host calls that pause its
/// CPU time limit are checked against.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct HostBudget {
    started: f64,
}

impl HostBudget {
    /// The budget of a request that begins at `now`, in milliseconds.
    pub fn begin(now: f64) -> Self {
        Self { started: now }
    }

    /// Admits a host call made at `now`, refusing it once the request has
    /// run too long, which ends the plugin's instance.
    pub fn admit(&mut self, now: f64) -> Result<(), PluginError> {
        if now - self.started > REQUEST_DEADLINE {
            return Err(PluginError::limit("the request ran longer than a minute"));
        }
        Ok(())
    }
}

/// The origin of an HTTPS URL, lowercased: `https://host[:port]`.
fn origin_of(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    let host = rest.split(['/', '?', '#']).next()?;
    (!host.is_empty() && !host.contains('@'))
        .then(|| format!("https://{}", host.to_ascii_lowercase()))
}

/// Whether a request to `requested` ended at `final_url` on another origin,
/// as a browser's synchronous request follows redirects (section 2.5): the
/// plugin is then told of the redirect, not given the other origin's answer.
pub fn redirected_away(requested: &str, final_url: &str) -> bool {
    !final_url.is_empty() && origin_of(requested) != origin_of(final_url)
}

#[cfg(test)]
mod tests {
    use super::{HostBudget, REQUEST_DEADLINE, redirected_away};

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
    fn instances_end_past_the_host_call_cap() {
        use crate::PluginError;
        use crate::capability::Grants;
        use crate::dispatch::{Dispatcher, MAX_CALLS_PER_REQUEST, Services};
        use serde_json::Value;

        struct Clock;
        impl Services for Clock {
            fn documents_list(&mut self, _: Option<&str>) -> Result<Value, PluginError> {
                unreachable!()
            }
            fn document_get(&mut self, _: &str) -> Result<Value, PluginError> {
                unreachable!()
            }
            fn document_create(&mut self, _: &Value) -> Result<Value, PluginError> {
                unreachable!()
            }
            fn document_edit(&mut self, _: &str, _: &Value) -> Result<Value, PluginError> {
                unreachable!()
            }
            fn data_get(&mut self, _: &str, _: &Value) -> Result<Value, PluginError> {
                unreachable!()
            }
            fn data_set(&mut self, _: &str, _: &Value, _: &Value) -> Result<Value, PluginError> {
                unreachable!()
            }
            fn fetch(&mut self, _: &Value) -> Result<Value, PluginError> {
                unreachable!()
            }
            fn credential_get(&mut self, _: &str, _: &str) -> Result<Value, PluginError> {
                unreachable!()
            }
            fn credential_set(
                &mut self,
                _: &str,
                _: &str,
                _: Option<&str>,
            ) -> Result<Value, PluginError> {
                unreachable!()
            }
            fn notify(&mut self, _: &str, _: &Value) -> Result<Value, PluginError> {
                unreachable!()
            }
        }
        let mut dispatcher = Dispatcher::new("org.example.clock", Grants::default());
        dispatcher.begin("render", Vec::new());
        let call = br#"{"method":"time.now","params":{}}"#;
        for _ in 0..MAX_CALLS_PER_REQUEST {
            dispatcher.handle(&mut Clock, call);
        }
        assert!(!dispatcher.exhausted());
        dispatcher.handle(&mut Clock, call);
        assert!(dispatcher.exhausted());
        dispatcher.begin("render", Vec::new());
        assert!(!dispatcher.exhausted());
    }

    #[test]
    fn redirects_to_other_origins_are_noticed() {
        let api = "https://api.example.com/v1/items";
        assert!(!redirected_away(api, "https://API.example.com/v2/items"));
        assert!(!redirected_away(api, ""));
        assert!(redirected_away(api, "https://evil.example/items"));
        assert!(redirected_away(api, "https://api.example.com:8443/items"));
        assert!(redirected_away(api, "http://api.example.com/items"));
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
