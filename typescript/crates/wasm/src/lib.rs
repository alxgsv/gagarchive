//! The reader for browsers. Transport, limits and the public API are in
//! src/shared and src/browser, which Node.js uses with its own native module.

use gaga_core::{Error, ErrorKind, ReadOptions};
use gaga_js_common::{Batch, Failure, Opened, Producer, Source, pairing};
use js_sys::{Array, BigUint64Array, JsString, Object, Reflect, Uint8Array, Uint32Array};
use std::rc::Rc;
use tokio::sync::Mutex;
use wasm_bindgen::prelude::*;

type Result<T> = std::result::Result<T, JsValue>;

fn raise(error: Error) -> JsValue {
    JsError::new(&Failure::from(&error).encode("")).into()
}

#[wasm_bindgen(typescript_custom_section)]
const TYPES: &str = "interface Columns {
    paths: string[];
    numbers: BigUint64Array;
    flags: Uint32Array;
    digests: Uint8Array;
}";

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(typescript_type = "Columns")]
    pub type Columns;

    /// A function that receives read requests and answers through the session.
    #[wasm_bindgen(
        typescript_type = "(id: number, target: number, offset: bigint, length: number) => void"
    )]
    pub type Notify;
    #[wasm_bindgen(method, catch)]
    fn call(
        this: &Notify,
        receiver: &JsValue,
        id: u32,
        target: u32,
        offset: u64,
        length: u32,
    ) -> Result<()>;
}

/// One operation with its callbacks and cancellation.
#[wasm_bindgen]
pub struct Session(gaga_js_common::Session);

#[wasm_bindgen]
impl Session {
    #[wasm_bindgen(constructor)]
    pub fn new(notify: Notify) -> Self {
        let notify = move |request: gaga_js_common::Request| {
            notify
                .call(
                    &JsValue::UNDEFINED,
                    request.id,
                    request.target,
                    request.offset,
                    request.length,
                )
                .map_err(|_| Error::new(ErrorKind::Unavailable, "call JavaScript"))
        };
        Self(gaga_js_common::Session::new(Some(Box::new(notify))))
    }

    pub fn cancel(&self) {
        self.0.cancel();
    }
    pub fn reply(&self, id: u32, data: Option<Vec<u8>>) {
        self.0.reply(id, data);
    }
    pub fn fail(&self, id: u32) {
        self.0.fail(id);
    }
}

fn columns(batch: Batch) -> Result<Columns> {
    let paths: Array = batch
        .paths
        .iter()
        .map(|path| JsString::from(&**path))
        .collect();
    let object = Object::new();
    for (name, value) in [
        ("paths", JsValue::from(paths)),
        ("numbers", BigUint64Array::from(&batch.numbers[..]).into()),
        ("flags", Uint32Array::from(&batch.flags[..]).into()),
        ("digests", Uint8Array::from(&batch.digests[..]).into()),
    ] {
        Reflect::set(&object, &name.into(), &value)?;
    }
    Ok(object.unchecked_into())
}

#[wasm_bindgen]
pub struct Reader(Rc<Opened>);

/// Open JavaScript sources of these sizes. The archive is target 0 and the
/// index is target 1 of all requests.
#[wasm_bindgen(js_name = openReader)]
pub async fn open_reader(
    session: &Session,
    archive: Option<u64>,
    index: Option<u64>,
    max_root_bytes: Option<u64>,
    max_output_bytes: Option<u64>,
    max_directory_bytes: Option<u64>,
) -> Result<Reader> {
    let default = ReadOptions::default();
    let options = ReadOptions {
        max_root_bytes: max_root_bytes.unwrap_or(default.max_root_bytes),
        max_output_bytes: max_output_bytes.unwrap_or(default.max_output_bytes),
        max_directory_bytes: max_directory_bytes.unwrap_or(default.max_directory_bytes),
    };
    let source = |target, size: Option<u64>| size.map(|size| Source::JavaScript { target, size });
    let open = Opened::open(source(0, archive), source(1, index), options);
    let opened = session.0.run(open).await.map_err(raise)?;
    Ok(Reader(Rc::new(opened)))
}

#[wasm_bindgen]
impl Reader {
    pub fn id(&self) -> Vec<u8> {
        self.0.reader().info().archive_id.into()
    }
    /// Sizes of the archive and its index, then counts of entries and pages.
    pub fn info(&self) -> Vec<u64> {
        let info = self.0.reader().info();
        vec![
            info.archive_size,
            info.index_size,
            info.entry_count,
            info.page_count,
        ]
    }
    pub fn pairing(&self) -> String {
        pairing(self.0.reader().pairing()).into()
    }

    pub async fn lookup(&self, session: &Session, path: &str) -> Result<Columns> {
        let lookup = self.0.lookup(path);
        columns(session.0.run(lookup).await.map_err(raise)?)
    }

    pub fn entries(&self, session: &Session, directory: String, size: usize) -> Entries {
        let (opened, session) = (Rc::clone(&self.0), session.0.clone());
        Entries(Mutex::new(Producer::new(|queue| {
            Box::pin(async move {
                let entries = opened.entries(&directory, size, queue);
                session.run(entries).await
            })
        })))
    }

    pub fn stream(&self, session: &Session, path: String) -> Blocks {
        let (opened, session) = (Rc::clone(&self.0), session.0.clone());
        Blocks(Mutex::new(Producer::new(|queue| {
            Box::pin(async move {
                let sink = move |block| {
                    queue.push(block);
                    Ok(())
                };
                session.run(opened.read(&path, sink)).await
            })
        })))
    }

    pub async fn verify(&self, session: &Session) -> Result<()> {
        session.0.run(self.0.verify()).await.map_err(raise)
    }
}

/// Batches of entries. Nothing happens between two calls of next.
#[wasm_bindgen]
pub struct Entries(Mutex<Producer<Batch>>);

#[wasm_bindgen]
impl Entries {
    pub async fn next(&self) -> Result<Option<Columns>> {
        let batch = self.0.lock().await.next().await.map_err(raise)?;
        batch.map(columns).transpose()
    }
}

/// Decoded blocks of one file. The end follows a successful digest check.
#[wasm_bindgen]
pub struct Blocks(Mutex<Producer<Vec<u8>>>);

#[wasm_bindgen]
impl Blocks {
    pub async fn next(&self) -> Result<Option<Uint8Array>> {
        let block = self.0.lock().await.next().await.map_err(raise)?;
        Ok(block.map(|block| Uint8Array::from(&block[..])))
    }
}
