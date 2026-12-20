use gaga_core::{Codec, FileSource, Reader, Writer};
use std::fs::File;

fn main() -> gaga_core::Result<()> {
    let file = File::create_new("from-core.gga").unwrap();
    let mut writer = Writer::new(file, Default::default())?;
    writer.add_file("note", Default::default(), Codec::Zstandard, &b"hello"[..])?;
    writer.finish()?;

    let source = FileSource::new(File::open("from-cli.gga").unwrap())?;
    let reader = Reader::open(&source, Default::default())?;
    reader.verify()?;
    let mut bytes = Vec::new();
    reader.read_to("note", &mut bytes)?;
    assert_eq!(bytes, b"hello");

    #[cfg(feature = "local")]
    {
        use gaga_app::{ArchiveOptions, OperationContext, PackJobs, PackOptions, verify};

        let mut ignore = |_| {};
        let mut ctx = OperationContext::new(&mut ignore);
        verify(&ArchiveOptions::new("from-core.gga"), &mut ctx)?;
        let jobs = PackJobs::new("jobs")?;
        let id = jobs.create_pack(&PackOptions::new("note", "from-app.gga"), &ctx)?;
        assert_eq!(jobs.resume(&id, &mut ctx)?.entries, 1);
    }
    #[cfg(feature = "cloud")]
    {
        use gaga_app::s3::{S3Uri, UploadJobs};
        let _options = gaga_app::HttpOptions::default();
        let uri: S3Uri = "s3://photos/archives/tree.gga".parse()?;
        assert_eq!(uri.key(), "archives/tree.gga");
        assert!(UploadJobs::new("jobs")?.list()?.is_empty());
    }
    Ok(())
}
