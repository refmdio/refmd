//! Declares the `hax` configuration, which the protocol verification tooling
//! sets when it extracts models of this crate (see `proverif/` and
//! `tests/proverif.rs`).

fn main() {
    println!("cargo::rustc-check-cfg=cfg(hax)");
}
