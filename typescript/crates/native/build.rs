//! Set up the Node-API linking and leave local symbols out of release builds.

use std::env::var;

fn main() {
    napi_build::setup();
    if var("PROFILE").as_deref() != Ok("release") {
        return;
    }
    match var("CARGO_CFG_TARGET_OS").as_deref() {
        Ok("macos") => println!("cargo::rustc-link-arg-cdylib=-Wl,-x"),
        Ok("linux") => println!("cargo::rustc-link-arg-cdylib=-Wl,-s"),
        _ => (),
    }
}
