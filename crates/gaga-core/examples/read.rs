//! Run with cargo run -p gaga-core --example read.
use gaga_core::{Reader, Result};

fn main() -> Result<()> {
    let archive: &[u8] = include_bytes!("../../../tests/vectors/single.gga");
    let reader = Reader::open(archive, Default::default())?;
    for entry in reader.entries("")? {
        println!("{}", entry?.path);
    }
    let mut bytes = Vec::new();
    reader.read_to("a", &mut bytes)?;
    assert_eq!(bytes, b"abc");
    Ok(())
}
