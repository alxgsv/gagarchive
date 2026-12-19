//! Leave local symbols out of release libraries while linking.

use std::env::var;

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    if var("PROFILE").as_deref() != Ok("release") {
        return;
    }
    match var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("macos") => println!("cargo::rustc-link-arg-cdylib=-Wl,-x"),
        Ok("linux") => println!("cargo::rustc-link-arg-cdylib=-Wl,-s"),
        _ => (),
    }
}
