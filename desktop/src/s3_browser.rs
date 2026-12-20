//! Browse one S3 prefix at a time. Listing never opens or restores an object.
use super::{Busy, Desktop, errors, locations::Address, make_s3_client};
use gaga_app::{CancellationToken, s3::FolderPage};
use gpui_kit::*;
use std::sync::Arc;

pub(super) struct Folder {
    pub address: Address,
    pub page: FolderPage,
    // Only continuation tokens are retained, not the contents of earlier pages.
    pub history: Vec<String>,
}

impl Folder {
    pub fn child(&self, key: &str) -> Address {
        let mut target = self.address.clone();
        target.uri = format!("s3://{}/{}", target.location().uri.bucket(), key);
        target
    }

    pub fn parent(&self) -> Option<Address> {
        let uri = self.address.location().uri;
        let name = uri.key().strip_suffix('/')?;
        let end = name.rfind('/').map_or(0, |slash| slash + 1);
        Some(self.child(&name[..end]))
    }
}

impl Desktop {
    pub(super) fn list_folder(
        &mut self,
        address: Address,
        history: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() || self.s3_open.is_none() {
            return;
        }
        let location = address.location();
        let factory = self.s3_factory();
        let token = CancellationToken::default();
        self.busy = Some(Busy::Running {
            label: "Listing S3 folder…",
            token: token.clone(),
            progress: Default::default(),
            show_bytes: false,
            job_id: None,
            pause_requested: false,
        });
        self.focus.focus(window, cx);
        cx.notify();
        cx.spawn_in(window, async move |view, cx| {
            let result = cx
                .background_spawn(async move {
                    token.check()?;
                    let client = make_s3_client(&factory, location.aws)?;
                    let mut page = client.list_folder_page(
                        &location.uri,
                        history.last().map(String::as_str),
                        &token,
                    )?;
                    if page
                        .next
                        .as_ref()
                        .is_some_and(|next| history.contains(next))
                    {
                        return Err(gaga_app::Error::new(
                            gaga_app::ErrorKind::Unavailable,
                            "repeated S3 continuation token",
                        ));
                    }
                    page.folders.retain(|key| {
                        !key.starts_with(".gaga/jobs/") && !key.contains(char::is_control)
                    });
                    page.objects.retain(|obj| {
                        let key = obj.key.to_ascii_lowercase();
                        !key.contains(char::is_control)
                            && (key.ends_with(".gga") || key.ends_with(".ggi"))
                    });
                    token.check()?;
                    Ok(Folder {
                        address,
                        history,
                        page,
                    })
                })
                .await;
            let _ = view.update_in(cx, |this, window, cx| {
                let Some(Busy::Running { token, .. }) = this.busy.take() else {
                    return;
                };
                match token.check().and(result) {
                    Ok(folder) => {
                        this.set_address(&folder.address, window, cx);
                        if let Some(panel) = &mut this.s3_open {
                            panel.folder = Some(Arc::new(folder));
                            panel.cursor = None;
                            panel.scroll.set_offset(point(px(0.), px(0.)));
                        }
                        this.focus.focus(window, cx);
                    }
                    Err(error) => {
                        if let Some(panel) = &mut this.s3_open {
                            panel.error = Some(errors::explain(error));
                            if panel.folder.is_none() {
                                this.s3_uri.update(cx, |input, cx| input.focus(window, cx));
                            }
                        }
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn back_to_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_locked() {
            return;
        }
        let Some(folder) = self.previous_folder.clone() else {
            return;
        };
        self.open_s3_panel(window, cx);
        self.set_address(&folder.address, window, cx);
        if let Some(panel) = &mut self.s3_open {
            panel.folder = Some(folder);
        }
        self.focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn move_folder_cursor(&mut self, down: bool, cx: &mut Context<Self>) {
        let Some(panel) = &mut self.s3_open else {
            return;
        };
        let Some(folder) = &panel.folder else {
            return;
        };
        let count = folder.page.folders.len() + folder.page.objects.len();
        if count == 0 {
            return;
        }
        let index = match panel.cursor {
            None if down => 0,
            None => count - 1,
            Some(index) if down => (index + 1).min(count - 1),
            Some(index) => index.saturating_sub(1),
        };
        panel.cursor = Some(index);
        panel.scroll.scroll_to_item(index);
        cx.notify();
    }

    pub(super) fn activate_folder_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(panel) = &self.s3_open else {
            return;
        };
        let (Some(folder), Some(i)) = (&panel.folder, panel.cursor) else {
            return;
        };
        if let Some(key) = folder.page.folders.get(i) {
            self.list_folder(folder.child(key), Vec::new(), window, cx);
        } else if let Some(object) = folder.page.objects.get(i - folder.page.folders.len())
            && (!panel.restore_index || object.key.ends_with(".gga"))
        {
            self.open_listed(&folder.child(&object.key), panel.restore_index, window, cx);
        }
    }

    pub(super) fn edit_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.s3_open {
            panel.folder = None;
            panel.error = None;
        }
        self.s3_uri.update(cx, |field, cx| field.focus(window, cx));
        cx.notify();
    }

    pub(super) fn browse_page(&mut self, step: i32, window: &mut Window, cx: &mut Context<Self>) {
        let Some(folder) = self.s3_open.as_ref().and_then(|p| p.folder.as_ref()) else {
            return;
        };
        let mut history = folder.history.clone();
        if step > 0 {
            let Some(next) = &folder.page.next else {
                return;
            };
            history.push(next.clone());
        } else if step < 0 && history.pop().is_none() {
            return;
        }
        self.list_folder(folder.address.clone(), history, window, cx);
    }

    pub(super) fn open_listed(
        &mut self,
        address: &Address,
        restore: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy.is_some() {
            return;
        }
        if restore {
            self.set_address(address, window, cx);
            self.review_restore(window, cx);
        } else {
            self.run_s3(address.location(), window, cx);
        }
    }
}
