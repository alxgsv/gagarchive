//! Generate the JavaScript glue for a compiled module.
//!
//! Usage: gaga-bindgen module.wasm out-dir

use std::env::args_os;
use std::error::Error;

fn main() -> Result<(), Box<dyn Error>> {
    let [_, input, output] = args_os()
        .collect::<Vec<_>>()
        .try_into()
        .map_err(|_| "expected a module and an output directory")?;
    wasm_bindgen_cli_support::Bindgen::new()
        .input_path(input)
        .web(true)?
        .typescript(true)
        .remove_name_section(true)
        .remove_producers_section(true)
        .generate(output)?;
    Ok(())
}
