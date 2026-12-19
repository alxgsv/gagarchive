//! Set up linking for Ruby and leave local symbols out of release builds.

use std::env::var;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    rb_sys_env::activate()?;
    if var("PROFILE").as_deref() == Ok("release") {
        match var("CARGO_CFG_TARGET_OS").as_deref() {
            Ok("macos") => println!("cargo::rustc-link-arg-cdylib=-Wl,-x"),
            Ok("linux") => println!("cargo::rustc-link-arg-cdylib=-Wl,-s"),
            _ => (),
        }
    }
    Ok(())
}
