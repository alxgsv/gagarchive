mod browser;

use browser::{Browser, Page, Summary};
use gaga_app::{CancellationToken, Error, ErrorKind, OperationContext};
use std::{
    error::Error as _,
    io,
    path::PathBuf,
    sync::{Arc, Mutex},
};
use tauri::{AppHandle, DragDropEvent, Emitter, Manager, State, WindowEvent};
use tauri_plugin_dialog::DialogExt;

#[derive(Default)]
struct Desktop {
    session: u32,
    current: Option<Arc<Browser>>,
    dropped: Option<PathBuf>,
    active: Option<(u32, CancellationToken)>,
}

type Shared = Mutex<Desktop>;
type Reply<T> = Result<T, String>;

impl Desktop {
    fn cancel(&self, operation_id: u32) {
        if let Some((id, token)) = &self.active
            && *id == operation_id
        {
            token.cancel();
        }
    }

    fn current(&self, id: u32) -> Reply<Arc<Browser>> {
        self.current
            .clone()
            .filter(|_| self.session == id)
            .ok_or_else(|| "The open file changed. Select the entry again.".into())
    }
}

fn explain(e: Error) -> String {
    // Both allocation of a destination file and writing decoded bytes
    // can fill the disk. Only inspect the typed cause, never its message.
    if e.source()
        .and_then(|cause| cause.downcast_ref::<io::Error>())
        .is_some_and(|cause| cause.kind() == io::ErrorKind::StorageFull)
    {
        return "Not enough disk space. Free up space or choose another destination.".into();
    }
    match e.kind() {
        ErrorKind::Malformed | ErrorKind::Integrity => {
            "Could not verify this file. Check the archive and its matching index."
        }
        ErrorKind::ResourceLimit => {
            "This file exceeds a desktop limit. Try the command-line reader."
        }
        ErrorKind::AlreadyExists => "A file already exists. Choose another destination.",
        ErrorKind::SourceChanged if e.operation() == "output directory changed" => {
            "The destination folder changed. Check it before extracting again."
        }
        ErrorKind::SourceChanged => "The archive or index changed. Open it again.",
        ErrorKind::Cancelled => "Operation cancelled.",
        _ => return e.to_string(),
    }
    .into()
}

async fn work<T: Send + 'static>(
    app: &AppHandle,
    operation_id: u32,
    operation: impl FnOnce(&mut OperationContext<'_>) -> gaga_app::Result<T> + Send + 'static,
) -> Reply<T> {
    let state = app.state::<Shared>();
    let token = CancellationToken::default();
    {
        let mut desktop = state.lock().unwrap();
        if desktop.active.is_some() {
            return Err("Another operation is in progress.".into());
        }
        desktop.active = Some((operation_id, token.clone()));
    }
    let _ = app.emit("operation-start", operation_id);
    let result = tauri::async_runtime::spawn_blocking(move || {
        operation(&mut OperationContext {
            cancellation: token,
            on_progress: &mut |_| {},
        })
    })
    .await;
    state.lock().unwrap().active = None;
    result
        .map_err(|_| "The operation stopped unexpectedly.")?
        .map_err(explain)
}

#[tauri::command]
fn cancel(state: State<'_, Shared>, operation_id: u32) {
    state.lock().unwrap().cancel(operation_id);
}

#[tauri::command]
async fn open_archive(app: AppHandle, dropped: bool, operation_id: u32) -> Reply<Option<Summary>> {
    let state = app.state::<Shared>();
    let path = if dropped {
        state
            .lock()
            .unwrap()
            .dropped
            .take()
            .ok_or("Drop one archive or index.")?
    } else {
        let Some(file) = app
            .dialog()
            .file()
            .add_filter("Gagarchive", &["gga", "ggi"])
            .blocking_pick_file()
        else {
            return Ok(None);
        };
        file.into_path().map_err(|_| "Choose a local file.")?
    };
    let browser = work(&app, operation_id, move |ctx| Browser::open(path, ctx)).await?;
    let mut desktop = state.lock().unwrap();
    desktop.session += 1;
    let summary = browser.summary(desktop.session);
    desktop.current = Some(Arc::new(browser));
    Ok(Some(summary))
}

#[tauri::command]
async fn page(
    state: State<'_, Shared>,
    session: u32,
    filter: String,
    offset: usize,
) -> Reply<Page> {
    let browser = state.lock().unwrap().current(session)?;
    Ok(browser.page(&filter, offset))
}

#[tauri::command]
async fn extract_entry(
    app: AppHandle,
    session: u32,
    id: usize,
    operation_id: u32,
) -> Reply<Option<u64>> {
    let browser = app.state::<Shared>().lock().unwrap().current(session)?;
    let Some(folder) = app
        .dialog()
        .file()
        .set_title("Extract into folder")
        .blocking_pick_folder()
    else {
        return Ok(None);
    };
    let target = folder.into_path().map_err(|_| "Choose a local folder.")?;
    let report = work(&app, operation_id, move |ctx| {
        browser.extract(id, &target, ctx)
    })
    .await?;
    Ok(Some(report.progress.completed_entries))
}

fn main() {
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(Shared::default())
        .on_window_event(|window, event| {
            if let WindowEvent::DragDrop(DragDropEvent::Drop { paths, .. }) = event {
                let state = window.state::<Shared>();
                let mut desktop = state.lock().unwrap();
                desktop.dropped = (paths.len() == 1).then(|| paths[0].clone());
                drop(desktop);
                let _ = window.emit("archive-drop", ());
            }
        })
        .invoke_handler(tauri::generate_handler![
            open_archive,
            page,
            extract_entry,
            cancel
        ])
        .run(tauri::generate_context!())
        .expect("start Gagarchive");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delayed_cancel_cannot_cancel_the_next_operation() {
        let token = CancellationToken::default();
        let desktop = Desktop {
            active: Some((2, token.clone())),
            ..Desktop::default()
        };
        desktop.cancel(1);
        token.check().unwrap();
        desktop.cancel(2);
        assert_eq!(token.check().unwrap_err().kind(), ErrorKind::Cancelled);
    }

    #[test]
    fn storage_full_is_distinct_from_desktop_limits_and_redacts_io_details() {
        for kind in [ErrorKind::ResourceLimit, ErrorKind::Unavailable] {
            let cause = std::io::Error::new(std::io::ErrorKind::StorageFull, "private-path");
            let message = explain(Error::new(kind, "write decoded bytes").with_source(cause));
            assert!(message.contains("disk space"));
            assert!(!message.contains("private-path"));
        }
        let limit = Error::new(ErrorKind::ResourceLimit, "bound desktop entry names");
        assert!(explain(limit).contains("desktop limit"));
    }

    #[test]
    fn changed_destination_is_distinct_from_changed_archive() {
        let changed = |op| explain(Error::new(ErrorKind::SourceChanged, op));
        assert!(changed("output directory changed").contains("destination folder"));
        assert!(changed("archive or index changed since listing").contains("archive or index"));
    }
}
