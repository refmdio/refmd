//! Shared pure-Rust Neovim integration runtime for RefMD:
//! MessagePack-RPC codec ([`msgpack`]), Neovim UI/RPC protocol ([`protocol`]),
//! in-memory WASI virtual filesystem ([`vfs`]), ring-buffer read geometry,
//! WASI argv/env builders, and the native Wasmtime WASI host ([`native`]).

#[cfg(any(test, feature = "fuzzing"))]
pub mod fuzz;
pub mod msgpack;
#[cfg(all(not(target_arch = "wasm32"), feature = "native-runtime"))]
pub mod native;
pub mod protocol;
#[cfg(any(test, feature = "vfs"))]
pub mod vfs;

/// Byte length of the SharedArrayBuffer control header (`head`, `tail`,
/// `closed`, `wait_slot`, each 4 bytes).
pub const RING_HEADER: usize = 16;

/// Planned contiguous copy ranges for reading up to `max_len` bytes from a
/// circular buffer of capacity `cap`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RingRead {
    pub first_start: usize,
    pub first_len: usize,
    pub second_len: usize,
    pub new_head: usize,
}

impl RingRead {
    pub fn total(&self) -> usize {
        self.first_len + self.second_len
    }
}

/// Computes the read ranges for a circular ring buffer given `(cap, head, tail, max_len)`.
/// Returns `None` when `cap == 0`, `max_len == 0`, or the ring is empty (`head == tail`).
pub fn plan_ring_read(cap: usize, head: usize, tail: usize, max_len: usize) -> Option<RingRead> {
    if cap == 0 || max_len == 0 || head == tail || head >= cap || tail >= cap {
        return None;
    }
    let avail = if tail >= head {
        tail - head
    } else {
        cap - head + tail
    };
    let take = avail.min(max_len);
    let first_len = take.min(cap - head);
    let second_len = take - first_len;
    let new_head = (head + take) % cap;
    Some(RingRead {
        first_start: head,
        first_len,
        second_len,
        new_head,
    })
}

/// Builds NUL-terminated WASI `argv` entries for headless embedded Neovim.
pub fn build_wasi_args(has_init: bool) -> Vec<Vec<u8>> {
    let mut raw = vec!["nvim", "--headless", "--embed", "-i", "NONE", "-n"];
    if has_init {
        raw.extend(["-u", "/nvim/home/.config/nvim/init.lua"]);
    } else {
        raw.extend(["-u", "NORC"]);
    }
    raw.into_iter()
        .map(|s| {
            let mut b = s.as_bytes().to_vec();
            b.push(0);
            b
        })
        .collect()
}

/// Builds NUL-terminated WASI `environ` entries rooted at `/nvim`.
pub fn build_wasi_env() -> Vec<Vec<u8>> {
    [
        "VIMRUNTIME=/nvim/runtime",
        "HOME=/nvim/home",
        "PWD=/nvim",
        "XDG_CONFIG_HOME=/nvim/home/.config",
        "XDG_DATA_HOME=/nvim/home/.local/share",
        "XDG_STATE_HOME=/nvim/home/.local/state",
        "TMPDIR=/nvim/tmp",
        "COLUMNS=120",
        "LINES=40",
    ]
    .into_iter()
    .map(|s| {
        let mut b = s.as_bytes().to_vec();
        b.push(0);
        b
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::vfs::{Vfs, join_path, normalize};
    use super::{RingRead, build_wasi_args, build_wasi_env, plan_ring_read};

    #[test]
    fn ring_read_handles_empty_linear_and_wraparound() {
        assert_eq!(plan_ring_read(0, 0, 0, 10), None);
        assert_eq!(plan_ring_read(16, 4, 4, 10), None);
        assert_eq!(plan_ring_read(16, 2, 10, 0), None);

        // Linear slice capped by max_len.
        assert_eq!(
            plan_ring_read(16, 2, 10, 5),
            Some(RingRead {
                first_start: 2,
                first_len: 5,
                second_len: 0,
                new_head: 7,
            })
        );

        // Wrap-around across ring boundary.
        let plan = plan_ring_read(16, 12, 5, 10).expect("wrap read");
        assert_eq!(plan.first_start, 12);
        assert_eq!(plan.first_len, 4);
        assert_eq!(plan.second_len, 5);
        assert_eq!(plan.total(), 9);
        assert_eq!(plan.new_head, 5);
    }

    #[test]
    fn wasi_args_and_env_are_nul_terminated() {
        let no_init = build_wasi_args(false);
        assert!(no_init.iter().all(|a| a.ends_with(&[0])));
        assert!(no_init.iter().any(|a| a == b"NORC\0"));

        let with_init = build_wasi_args(true);
        assert!(
            with_init
                .iter()
                .any(|a| a == b"/nvim/home/.config/nvim/init.lua\0")
        );

        let env = build_wasi_env();
        assert!(env.iter().all(|e| e.ends_with(&[0])));
        assert!(env.iter().any(|e| e == b"VIMRUNTIME=/nvim/runtime\0"));
    }

    #[test]
    fn vfs_normalizes_paths_and_lists_entries() {
        assert_eq!(normalize("/a//b/./c/../d"), "a/b/d");
        assert_eq!(
            join_path("home/.config", "../.local/share"),
            "home/.local/share"
        );

        let mut vfs = Vfs::new();
        assert!(vfs.is_dir("home/.config/nvim"));
        vfs.write_file(
            "home/.config/nvim/init.lua",
            b"vim.o.number = true".to_vec(),
        );
        assert!(vfs.is_file("home/.config/nvim/init.lua"));
        assert_eq!(vfs.file_len("home/.config/nvim/init.lua"), Some(19));

        assert!(vfs.rename("home/.config/nvim/init.lua", "home/.config/nvim/backup.lua"));
        assert!(!vfs.is_file("home/.config/nvim/init.lua"));
        assert_eq!(
            vfs.read_file("home/.config/nvim/backup.lua"),
            Some(&b"vim.o.number = true"[..])
        );
        assert_eq!(
            vfs.list_dir("home/.config/nvim"),
            vec![("backup.lua".to_owned(), false)]
        );
        assert!(vfs.remove_file("home/.config/nvim/backup.lua"));
        assert!(vfs.list_dir("home/.config/nvim").is_empty());
    }
}
