//! Run with cargo run -p gaga-core --example write.
use gaga_core::{Codec, EntryMetadata, Reader, Result, Writer};
use std::io::{self, Read};

fn main() -> Result<()> {
    // Vec<u8> implements Write without Seek. A pipe can be used the same way.
    let mut archive = Vec::new();
    let mut index = Vec::new();
    let mut writer = Writer::new(&mut archive, Default::default())?;
    let metadata = EntryMetadata::default();
    writer.add_directory("data", metadata)?;
    writer.add_file("data/hello", metadata, Codec::Store, "Привет".as_bytes())?;
    writer.add_file(
        "data/zeros",
        metadata,
        Codec::Zstandard,
        io::repeat(0).take(200_000),
    )?;
    let info = writer.finish_with_index(&mut index)?;

    let reader = Reader::open_pair(&archive[..], &index[..], Default::default())?;
    reader.verify()?;
    let mut bytes = Vec::new();
    reader.read_to("data/hello", &mut bytes)?;
    assert_eq!(bytes, "Привет".as_bytes());
    println!(
        "{} entries, {} archive bytes, {} index bytes",
        info.entry_count, info.archive_size, info.index_size
    );
    Ok(())
}
