use clap::{Args, Parser, Subcommand, ValueEnum};
use gaga_app::{
    ArchiveOptions, Compression, EntryKind, Error, ErrorKind, ExtractOptions, Limits,
    OperationContext, PackOptions, Progress, Result,
};
use serde_json::{Value, json};
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "gaga",
    version,
    about = "Create, inspect and restore Gagarchive files"
)]
struct Cli {
    /// Emit JSON Lines on stdout.
    #[arg(long, global = true)]
    json: bool,
    /// Report cumulative counters on stderr.
    #[arg(long, global = true)]
    progress: bool,
    /// Limit input bytes for packing or decoded bytes for extraction and verification.
    #[arg(long, global = true)]
    max_bytes: Option<u64>,
    /// Limit the number of entries in the entire archive.
    #[arg(long, global = true)]
    max_entries: Option<u64>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
struct Archive {
    #[cfg_attr(feature = "http", arg(help = "Local file or HTTP(S) URL"))]
    #[cfg_attr(not(feature = "http"), arg(help = "Local file"))]
    archive: PathBuf,
    /// Ignore a local sibling .ggi and use the embedded index.
    #[arg(long)]
    embedded_only: bool,
    /// Match an explicit remote .ggi against the HTTP(S) archive.
    #[cfg(feature = "http")]
    #[arg(long, conflicts_with = "embedded_only")]
    index_url: Option<String>,
}

fn remote_url(path: &std::path::Path) -> Option<&str> {
    path.to_str().filter(|text| {
        text.split_once("://").is_some_and(|(scheme, _)| {
            scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")
        })
    })
}

impl Archive {
    fn options(self, limits: Limits) -> Result<ArchiveOptions> {
        let mut options = if let Some(url) = remote_url(&self.archive) {
            #[cfg(feature = "http")]
            {
                let object = gaga_app::HttpSource::open(url)?;
                let index = self
                    .index_url
                    .as_deref()
                    .map(gaga_app::HttpSource::open)
                    .transpose()?;
                ArchiveOptions::http(object, index)
            }
            #[cfg(not(feature = "http"))]
            {
                let _ = url;
                return Err(Error::new(ErrorKind::Unsupported, "HTTP support disabled"));
            }
        } else {
            #[cfg(feature = "http")]
            if self.index_url.is_some() {
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    "--index-url requires an HTTP(S) archive",
                ));
            }
            ArchiveOptions::new(self.archive)
        };
        options.limits = limits;
        options.embedded_only = self.embedded_only;
        Ok(options)
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum Policy {
    Auto,
    Store,
    Zstd,
}

#[derive(Subcommand)]
enum Command {
    /// Archive a file or the contents of a directory.
    Pack {
        source: PathBuf,
        #[arg(short, long)]
        output: PathBuf,
        /// Also create the sibling .ggi.
        #[arg(long)]
        index: bool,
        #[arg(long, value_enum)]
        compression: Option<Policy>,
        /// Limit bytes used by the temporary SQLite inventory file.
        #[arg(long)]
        max_inventory_bytes: Option<u64>,
    },
    /// Rebuild the external index without decoding files.
    Index {
        archive: PathBuf,
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// List an archive, offline .ggi, file or subtree.
    Ls {
        #[command(flatten)]
        source: Archive,
        path: Option<String>,
    },
    /// Check all entries, payloads and any associated external index.
    Verify {
        #[command(flatten)]
        source: Archive,
    },
    /// Extract one file, a subtree or the entire archive without overwrites.
    Extract {
        #[command(flatten)]
        source: Archive,
        path: Option<String>,
        /// Target directory, defaulting to the current directory.
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
}

fn emit(
    out: &mut impl Write,
    machine: bool,
    value: Value,
    text: std::fmt::Arguments<'_>,
) -> Result<()> {
    let result = if machine {
        writeln!(out, "{value}")
    } else {
        writeln!(out, "{text}")
    };
    result.map_err(|e| Error::new(ErrorKind::Unavailable, "write stdout").with_source(e))
}

fn run(cli: Cli) -> Result<()> {
    let mut limits = Limits::default();
    if let Some(n) = cli.max_bytes {
        limits.read.max_output_bytes = n;
    }
    if let Some(n) = cli.max_entries {
        limits.max_entries = n;
    }
    let mut report = |p: Progress| {
        if cli.progress {
            let _ = writeln!(
                io::stderr(),
                "{} entries, {} bytes in, {} bytes out",
                p.completed_entries,
                p.input_bytes,
                p.output_bytes
            );
        }
    };
    let mut ctx = OperationContext::new(&mut report);
    let token = ctx.cancellation.clone();
    ctrlc::set_handler(move || token.cancel())
        .map_err(|e| Error::new(ErrorKind::Unavailable, "install Ctrl+C handler").with_source(e))?;
    let mut out = io::stdout().lock();
    match cli.command {
        Command::Pack {
            source,
            output,
            index,
            compression,
            max_inventory_bytes,
        } => {
            let mut options = PackOptions::new(source, output);
            options.create_external_index = index;
            options.max_inventory_bytes = max_inventory_bytes;
            options.limits = limits;
            if let Some(policy) = compression {
                options.compression = match policy {
                    Policy::Auto => Compression::Auto,
                    Policy::Store => Compression::Store,
                    Policy::Zstd => Compression::Zstandard,
                };
            }
            let result = gaga_app::pack(&options, &mut ctx)?;
            emit(
                &mut out,
                cli.json,
                json!({"entries":result.entries,"archive_size":result.archive_size,"index_size":result.index_size}),
                format_args!(
                    "Packed {} entries into {} bytes",
                    result.entries, result.archive_size
                ),
            )
        }
        Command::Index { archive, output } => {
            #[cfg(feature = "http")]
            if remote_url(&archive).is_some() && output.is_none() {
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    "specify -o for a remote archive",
                ));
            }
            let options = Archive {
                archive,
                embedded_only: true,
                #[cfg(feature = "http")]
                index_url: None,
            }
            .options(limits)?;
            let result = gaga_app::index(&options, output.as_deref(), &mut ctx)?;
            emit(
                &mut out,
                cli.json,
                json!({"path":result.destination.to_string_lossy(),"index_size":result.info.index_size}),
                format_args!(
                    "Wrote {} index bytes to {}",
                    result.info.index_size,
                    result.destination.display()
                ),
            )
        }
        Command::Ls { source, path } => {
            gaga_app::list(
                &source.options(limits)?,
                path.as_deref(),
                &mut ctx,
                |entry| {
                    let directory = entry.kind == EntryKind::Directory;
                    let name = if entry.path.chars().any(char::is_control) {
                        format!("{:?}", entry.path)
                    } else {
                        entry.path.clone()
                    };
                    emit(
                        &mut out,
                        cli.json,
                        json!({
                            "path":entry.path,"kind":if directory {"directory"} else {"file"},
                            "codec":match entry.codec {gaga_app::Codec::Store=>"store",gaga_app::Codec::Zstandard=>"zstd"},
                            "original_size":entry.original_size,"stored_size":entry.stored_size,
                            "mode":entry.mode,"mtime_ns":entry.mtime_ns.map(|n| n.to_string())
                        }),
                        format_args!("{}{}", name, if directory { "/" } else { "" }),
                    )
                },
            )?;
            Ok(())
        }
        Command::Verify { source } => {
            let result = gaga_app::verify(&source.options(limits)?, &mut ctx)?;
            emit(
                &mut out,
                cli.json,
                json!({"verified":true,"entries":result.info.entry_count}),
                format_args!("Verified {} entries", result.info.entry_count),
            )
        }
        Command::Extract {
            source,
            path,
            output,
        } => {
            let mut options = ExtractOptions::from_archive(source.options(limits)?);
            options.path = path;
            if let Some(output) = output {
                options.destination = output;
            }
            let result = gaga_app::extract(&options, &mut ctx)?;
            emit(
                &mut out,
                cli.json,
                json!({"entries":result.progress.completed_entries,"bytes":result.progress.output_bytes}),
                format_args!(
                    "Extracted {} entries ({} bytes)",
                    result.progress.completed_entries, result.progress.output_bytes
                ),
            )
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::try_parse().unwrap_or_else(|error| {
        // clap normally quotes unexpected arguments, including entire signed URLs.
        if error.use_stderr() && error.to_string().contains("://") {
            eprintln!("gaga: invalid arguments (URL omitted). See gaga --help.");
            std::process::exit(2);
        }
        error.exit()
    });
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("gaga: {error}");
            ExitCode::from(match error.kind() {
                ErrorKind::NotFound => 3,
                ErrorKind::Integrity | ErrorKind::Malformed => 4,
                ErrorKind::Unsupported => 5,
                ErrorKind::ResourceLimit => 6,
                ErrorKind::AlreadyExists => 7,
                ErrorKind::SourceChanged => 8,
                ErrorKind::Cancelled => 130,
                _ => 1,
            })
        }
    }
}
