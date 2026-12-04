//! Build settings of the engine.

fn main() {
    // ML-DSA and ML-KEM keep large values on the stack. Unoptimized
    // WebAssembly builds need more than the default 1 MiB stack for them.
    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("wasm32") {
        println!("cargo::rustc-link-arg-tests=-zstack-size=8388608");
        println!("cargo::rustc-link-arg-bins=-zstack-size=8388608");
    }
}
