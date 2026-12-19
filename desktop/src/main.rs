mod browser;
mod errors;
#[cfg(target_os = "macos")]
mod macos;
mod menu;
mod view;

use browser::{Browser, Page, Row};
use gaga_app::{CancellationToken, OperationContext, Pairing};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;
use std::{path::PathBuf, sync::Arc};

enum Request {
    Open,
    Extract { browser: Arc<Browser>, row: Row },
}

enum Outcome {
    Opened(Arc<Browser>),
    Extracted { directory: bool },
}

enum Busy {
    Choosing,
    Running {
        label: &'static str,
        token: CancellationToken,
    },
}

struct Desktop {
    browser: Option<Arc<Browser>>,
    filter: Entity<InputState>,
    page: Page,
    selected: usize,
    focus: FocusHandle,
    scroll: ScrollHandle,
    busy: Option<Busy>,
    notice: Option<String>,
    inspector: bool,
    #[cfg(target_os = "macos")]
    icons: std::cell::RefCell<macos::FileIcons>,
}

impl Desktop {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe_window_appearance(window, |_, window, cx| {
            view::set_appearance(window.appearance(), cx);
            cx.notify();
        })
        .detach();
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder("Search paths"));
        cx.subscribe_in(&filter, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) && this.busy.is_none() {
                this.load_page(0, cx);
            }
        })
        .detach();
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        Self {
            browser: None,
            filter,
            page: Page::default(),
            selected: 0,
            focus,
            scroll: ScrollHandle::default(),
            busy: None,
            notice: None,
            inspector: true,
            #[cfg(target_os = "macos")]
            icons: Default::default(),
        }
    }

    fn load_page(&mut self, offset: usize, cx: &mut Context<Self>) {
        if let Some(browser) = &self.browser {
            self.page = browser.page(&self.filter.read(cx).value(), offset);
            self.selected = 0;
            self.scroll.set_offset(point(px(0.), px(0.)));
            cx.notify();
        }
    }

    fn select(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_none() && index < self.page.rows.len() {
            self.selected = index;
            self.scroll.scroll_to_item(index);
            self.focus.focus(window, cx);
            cx.notify();
        }
    }

    fn turn_page(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let next = self.page.offset + self.page.rows.len();
        let offset = match forward {
            true if next < self.page.total => next,
            false if self.page.offset > 0 => self.page.previous,
            _ => return,
        };
        if self.busy.is_none() {
            self.load_page(offset, cx);
            self.focus.focus(window, cx);
        }
    }

    fn find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.filter.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
    }

    fn toggle_inspector(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.inspector = !self.inspector;
        cx.notify();
    }

    fn can_extract(&self) -> bool {
        self.browser
            .as_ref()
            .is_some_and(|b| b.report.pairing != Pairing::Unchecked)
            && self.page.rows.get(self.selected).is_some()
    }

    fn extract(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(browser) = &self.browser
            && browser.report.pairing != Pairing::Unchecked
            && let Some(row) = self.page.rows.get(self.selected)
        {
            self.choose(
                Request::Extract {
                    browser: browser.clone(),
                    row: row.clone(),
                },
                window,
                cx,
            );
        }
    }

    fn choose(&mut self, request: Request, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.busy = Some(Busy::Choosing);
        cx.notify();
        let open = matches!(request, Request::Open);
        let choice = cx.prompt_for_paths(PathPromptOptions {
            files: open,
            directories: !open,
            multiple: false,
            prompt: Some(if open { "Open" } else { "Extract here" }.into()),
        });
        cx.spawn_in(window, async move |view, cx| {
            let answer = choice.await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = None;
                match &answer {
                    Ok(Ok(Some(paths))) if let [path] = paths.as_slice() => {
                        this.run(request, path.clone(), window, cx)
                    }
                    Ok(Ok(None)) => {}
                    _ => this.notice = Some("Could not select a local path. Try again.".into()),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn drop_paths(&mut self, paths: &ExternalPaths, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        if let [path] = paths.paths() {
            self.run(Request::Open, path.clone(), window, cx);
        } else {
            self.notice = Some("Drop one archive or index.".into());
            cx.notify();
        }
    }

    fn run(
        &mut self,
        request: Request,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let token = CancellationToken::default();
        self.notice = None;
        self.busy = Some(Busy::Running {
            label: match request {
                Request::Open => "Reading index…",
                Request::Extract { .. } => "Extracting…",
            },
            token: token.clone(),
        });
        cx.notify();
        let task = cx.background_spawn(async move {
            let ctx = &mut OperationContext {
                cancellation: token,
                on_progress: &mut |_| {},
            };
            match request {
                Request::Open => Browser::open(path, ctx).map(|b| Outcome::Opened(Arc::new(b))),
                Request::Extract { browser, row } => {
                    browser
                        .extract(row.id, &path, ctx)
                        .map(|_| Outcome::Extracted {
                            directory: row.directory,
                        })
                }
            }
        });
        cx.spawn_in(window, async move |view, cx| {
            let result = task.await;
            let _ = view.update_in(cx, |this, window, cx| {
                this.busy = None;
                match result {
                    Ok(Outcome::Opened(browser)) => {
                        window.set_window_title(&browser.name);
                        this.browser = Some(browser);
                        #[cfg(target_os = "macos")]
                        this.icons.get_mut().clear(cx);
                        this.filter.update(cx, |filter, cx| {
                            filter.set_value("", window, cx);
                            filter.focus(window, cx);
                        });
                        this.load_page(0, cx);
                    }
                    Ok(Outcome::Extracted { directory }) => {
                        this.notice = Some(
                            if directory {
                                "Folder extracted."
                            } else {
                                "File extracted and verified."
                            }
                            .into(),
                        );
                    }
                    Err(error) => {
                        this.notice = Some(errors::explain(error));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        if self.busy.is_some() {
            if key.key == "escape"
                && let Some(Busy::Running { token, .. }) = &self.busy
            {
                token.cancel();
                cx.notify();
            }
            window.prevent_default();
            cx.stop_propagation();
            return;
        }
        let filter = self.filter.read(cx);
        let typing = filter.focus_handle(cx).is_focused(window);
        if typing && filter.is_composing() {
            return;
        }
        let plain = !key.modifiers.modified();
        let last = self.page.rows.len().saturating_sub(1);
        match key.key.as_str() {
            "enter" | "down" if typing && plain => self.select(0, window, cx),
            _ if !self.focus.is_focused(window) => return,
            "up" if plain => self.select(self.selected.saturating_sub(1), window, cx),
            "down" if plain => self.select((self.selected + 1).min(last), window, cx),
            "home" if plain => self.select(0, window, cx),
            "end" if plain => self.select(last, window, cx),
            "pageup" if plain => self.turn_page(false, window, cx),
            "pagedown" if plain => self.turn_page(true, window, cx),
            "enter" if plain => self.extract(window, cx),
            _ => return,
        }
        window.prevent_default();
        cx.stop_propagation();
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        if let Some(Busy::Running { token, .. }) = &self.busy {
            token.cancel();
        }
    }
}

fn main() {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(|cx| {
            gpui_kit::init(cx);
            view::init_theme(cx);
            menu::init(cx);
            cx.activate(true);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1000.), px(680.)),
                    cx,
                ))),
                window_min_size: Some(size(px(680.), px(480.))),
                titlebar: Some(TitlebarOptions {
                    title: Some("Gagarchive".into()),
                    traffic_light_position: Some(point(px(16.), px(19.))),
                    ..gpui_kit::component::TitleBar::title_bar_options()
                }),
                ..gpui_kit::component::TitleBar::window_options()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| Desktop::new(window, cx))
            })
            .detach_and_log_err(cx);
        });
}

#[cfg(test)]
mod tests;
