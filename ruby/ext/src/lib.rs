//! Ruby bindings for gaga-core and gaga-app.
//!
//! The module only offers steps. `Operation` runs the Format API on the
//! calling thread, and `Task` runs everything else on a native thread. Ruby
//! code in lib/gagarchive drives them, reads and writes IO objects and calls
//! blocks. Native code therefore holds no Ruby objects that the collector
//! would have to know, and no exception, `break` or `throw` ever crosses it.

mod app;
mod convert;
mod entries;
mod errors;
mod fork;
mod gvl;
mod reader;
#[cfg(feature = "s3")]
mod s3;
mod session;
mod task;
mod writer;

use app::{Limits, PackJobs, Selection, Source, Token};
use entries::Entry;
use magnus::{Class, Error, Module, Object, RModule, Ruby, function, method};
use reader::{Bytes, Reader};
use session::Operation;
use task::Task;
use writer::Writer;

#[magnus::init(name = "native")]
fn init(ruby: &Ruby) -> Result<(), Error> {
    fork::Process::loaded();
    let root = ruby.define_module("Gagarchive")?;
    let native = root.define_module("Native")?;
    native.const_set("VERSION", env!("CARGO_PKG_VERSION"))?;
    native.const_set("HTTP", cfg!(feature = "http"))?;
    native.const_set("S3", cfg!(feature = "s3"))?;
    native.const_set("BLOCK", writer::BLOCK)?;
    format(ruby, root, native)?;
    operations(ruby, native)?;
    application(ruby, root.define_module("App")?, native)?;
    #[cfg(feature = "s3")]
    cloud(ruby, native)?;
    Ok(())
}

/// Define a class whose instances come only from native code.
fn class(ruby: &Ruby, module: RModule, name: &str) -> Result<magnus::RClass, Error> {
    let class = module.define_class(name, ruby.class_object())?;
    class.undef_default_alloc_func();
    Ok(class)
}

fn format(ruby: &Ruby, root: RModule, native: RModule) -> Result<(), Error> {
    native.define_singleton_method("check_path", function!(convert::check_path, 1))?;
    native.define_singleton_method("open", function!(reader::open, 5))?;

    let bytes = class(ruby, root, "Bytes")?;
    bytes.define_singleton_method("new", function!(Bytes::new, 1))?;
    bytes.define_method("size", method!(Bytes::size, 0))?;

    let entry = class(ruby, root, "Entry")?;
    entry.define_method("path", method!(Entry::path, 0))?;
    entry.define_method("kind", method!(Entry::kind, 0))?;
    entry.define_method("codec", method!(Entry::codec, 0))?;
    entry.define_method("mode", method!(Entry::mode, 0))?;
    entry.define_method("mtime_ns", method!(Entry::mtime_ns, 0))?;
    entry.define_method("data_offset", method!(Entry::data_offset, 0))?;
    entry.define_method("stored_size", method!(Entry::stored_size, 0))?;
    entry.define_method("original_size", method!(Entry::original_size, 0))?;
    entry.define_method("content_digest", method!(Entry::content_digest, 0))?;
    entry.define_method("file?", method!(Entry::is_file, 0))?;
    entry.define_method("directory?", method!(Entry::is_directory, 0))?;
    entry.define_method("==", method!(Entry::equals, 1))?;
    entry.define_method("eql?", method!(Entry::equals, 1))?;
    entry.define_method("hash", method!(Entry::hash, 0))?;

    let reader = class(ruby, native, "Reader")?;
    reader.define_method("info", method!(Reader::info, 0))?;
    reader.define_method("pairing", method!(Reader::pairing, 0))?;
    reader.define_method("closed?", method!(Reader::is_closed, 0))?;
    reader.define_method("close", method!(Reader::close, 0))?;
    reader.define_method("lookup", method!(Reader::lookup, 1))?;
    reader.define_method("entries", method!(Reader::entries, 2))?;
    reader.define_method("blocks", method!(Reader::blocks, 3))?;
    reader.define_method("verify", method!(Reader::verify, 0))?;
    reader.define_method("verify_index", method!(Reader::verify_index, 0))?;

    let writer = class(ruby, native, "Writer")?;
    writer.define_singleton_method("new", function!(Writer::new, 5))?;
    writer.define_method("archive_id", method!(Writer::archive_id, 0))?;
    writer.define_singleton_method("check", function!(Writer::check, 4))?;
    writer.define_method("enter", method!(Writer::enter, 0))?;
    writer.define_method("leave", method!(Writer::leave, 0))?;
    writer.define_method("add", method!(Writer::add, 5))?;
    writer.define_method("add_stream", method!(Writer::add_stream, 5))?;
    writer.define_method("checkpoint", method!(Writer::checkpoint, 0))?;
    writer.define_method("finish", method!(Writer::finish, 0))?;
    writer.define_method("output", method!(Writer::output, 1))?;
    writer.define_method("close", method!(Writer::close, 0))?;
    writer.define_method("closed?", method!(Writer::is_closed, 0))
}

fn operations(ruby: &Ruby, native: RModule) -> Result<(), Error> {
    let operation = class(ruby, native, "Operation")?;
    operation.define_method("next", method!(Operation::next, 0))?;
    operation.define_method("block", method!(Operation::block, 1))?;
    operation.define_method("close", method!(Operation::close, 0))?;
    operation.define_method("supply", method!(Operation::supply, 1))?;
    operation.define_method("source", method!(Operation::source, 0))?;
    operation.define_method("offset", method!(Operation::offset, 0))?;
    operation.define_method("length", method!(Operation::length, 0))?;

    let task = class(ruby, native, "Task")?;
    task.define_method("wait", method!(Task::wait, 1))?;
    task.define_method("reply", method!(Task::reply, 1))?;
    task.define_method("progress", method!(Task::progress, 0))?;
    task.define_method("result", method!(Task::result, 0))?;
    task.define_method("stop", method!(Task::stop, 0))
}

fn application(ruby: &Ruby, app: RModule, native: RModule) -> Result<(), Error> {
    let token = class(ruby, app, "CancellationToken")?;
    token.define_singleton_method("new", function!(Token::new, 0))?;
    token.define_method("cancel", method!(Token::cancel, 0))?;
    token.define_method("cancelled?", method!(Token::is_cancelled, 0))?;
    class(ruby, app, "Limits")?;
    class(ruby, app, "Selection")?;
    class(ruby, app, "Source")?;

    native.define_singleton_method("limits", function!(Limits::new, 4))?;
    native.define_singleton_method("selection", function!(Selection::new, 2))?;
    native.define_singleton_method("local", function!(Source::local, 2))?;
    #[cfg(feature = "http")]
    native.define_singleton_method("http", function!(Source::http, 5))?;
    native.define_singleton_method("pack", function!(app::pack, 2))?;
    native.define_singleton_method("build_index", function!(app::build_index, 4))?;
    native.define_singleton_method("list_entries", function!(app::list_entries, 5))?;
    native.define_singleton_method("verify", function!(app::verify, 3))?;
    native.define_singleton_method("extract", function!(app::extract, 5))?;

    let jobs = class(ruby, native, "PackJobs")?;
    jobs.define_singleton_method("new", function!(PackJobs::new, 1))?;
    jobs.define_method("create", method!(PackJobs::create, 2))?;
    jobs.define_method("list", method!(PackJobs::list, 0))?;
    jobs.define_method("status", method!(PackJobs::status, 1))?;
    jobs.define_method("pause", method!(PackJobs::pause, 1))?;
    jobs.define_method("cancel", method!(PackJobs::cancel, 1))?;
    jobs.define_method("resume", method!(PackJobs::resume, 2))
}

#[cfg(feature = "s3")]
fn cloud(ruby: &Ruby, native: RModule) -> Result<(), Error> {
    use s3::{Client, Transfer, UploadJobs};
    let client = class(ruby, native, "Client")?;
    client.define_singleton_method("connect", function!(Client::connect, 2))?;
    client.define_method("identity", method!(Client::identity, 0))?;
    client.define_method("head", method!(Client::head, 1))?;
    client.define_method("list_objects", method!(Client::list_objects, 3))?;
    client.define_method("open", method!(Client::open, 4))?;
    client.define_method("pack", method!(Client::pack, 3))?;
    client.define_method("upload", method!(Client::upload, 3))?;
    client.define_method("restore_status", method!(Client::restore_status, 2))?;
    client.define_method("plan_restore", method!(Client::plan_restore, 4))?;
    client.define_method("restore", method!(Client::restore, 5))?;
    client.define_method("recover_index", method!(Client::recover_index, 5))?;

    let transfer = class(ruby, native, "Transfer")?;
    transfer.define_method("plan", method!(Transfer::plan, 0))?;
    transfer.define_method("execute", method!(Transfer::execute, 1))?;
    transfer.define_method("close", method!(Transfer::close, 0))?;
    transfer.define_method("closed?", method!(Transfer::is_closed, 0))?;

    let jobs = class(ruby, native, "UploadJobs")?;
    jobs.define_singleton_method("new", function!(UploadJobs::new, 1))?;
    jobs.define_method("create_pack", method!(UploadJobs::create_pack, 3))?;
    jobs.define_method("create_upload", method!(UploadJobs::create_upload, 3))?;
    jobs.define_method("list", method!(UploadJobs::list, 0))?;
    jobs.define_method("status", method!(UploadJobs::status, 1))?;
    jobs.define_method("pause", method!(UploadJobs::pause, 1))?;
    jobs.define_method("resume", method!(UploadJobs::resume, 3))?;
    jobs.define_method("cancel", method!(UploadJobs::cancel, 2))
}
