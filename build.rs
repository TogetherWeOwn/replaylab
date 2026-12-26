use std::env;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
        && env::var("OPT_LEVEL").as_deref() == Ok("0")
    {
        println!("cargo::rustc-link-arg-bin=replaylab=/STACK:2097152");
    }
}
