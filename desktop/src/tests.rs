//! Drive the same GPUI view, key handlers and path prompts as the native app.
use super::{Busy, Desktop, Request};
use gpui_kit::{
    AnyWindowHandle, App, AppContext, Context, ElementInputHandler, Entity, ExternalPaths,
    FileDropEvent, Focusable, InputHandler, PlatformInput, TestAppContext, Window, point, px, size,
};
use gpui_kit::{base::Root, test::TestWindowExt};
use std::fs;
use std::path::PathBuf;

fn vector(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../tests/vectors")
        .join(name)
}

struct Fixture {
    handle: AnyWindowHandle,
    view: Entity<Desktop>,
}

impl Fixture {
    fn new(cx: &mut TestAppContext) -> Self {
        cx.update(gpui_kit::init);
        cx.update(super::view::init_theme);
        cx.update(super::menu::init);
        let mut content = None;
        let handle = cx.open_window(
            size(px(900.), px(600.)),
            |window, cx: &mut Context<Root>| {
                let view = cx.new(|cx| Desktop::new(window, cx));
                content = Some(view.clone());
                Root::new(view, window, cx)
            },
        );
        cx.run_until_parked();
        Self {
            handle: handle.into(),
            view: content.unwrap(),
        }
    }

    fn update(&self, cx: &mut TestAppContext, f: impl FnOnce(&mut Window, &mut App)) {
        cx.update_window(self.handle, |_, w, cx| f(w, cx)).unwrap();
        cx.run_until_parked();
    }

    fn drop_file(&self, cx: &mut TestAppContext, path: PathBuf) {
        let paths = ExternalPaths([path].into_iter().collect());
        let position = point(px(90.), px(220.));
        for event in [
            FileDropEvent::Entered { position, paths },
            FileDropEvent::Submit { position },
        ] {
            self.update(cx, |w, cx| {
                w.render_frame(cx);
                w.dispatch_event(PlatformInput::FileDrop(event), cx);
            });
        }
    }

    fn open(&self, cx: &mut TestAppContext, name: &str) {
        self.update(cx, |w, cx| w.press("cmd-o", cx));
        cx.simulate_path_prompt_response(|options| {
            assert!(options.files && !options.directories && !options.multiple);
            Some(vec![vector(name)])
        });
        cx.run_until_parked();
        self.update(cx, |w, cx| {
            w.render_frame(cx);
            let view = self.view.read(cx);
            assert!(view.busy.is_none());
            assert!(view.filter.read(cx).focus_handle(cx).is_focused(w));
            assert_eq!(view.browser.as_ref().unwrap().name, name);
        });
    }
}

#[gpui_kit::test]
fn filter_and_enter_extract_the_current_unicode_path(cx: &mut TestAppContext) {
    let ui = Fixture::new(cx);
    ui.open(cx, "unicode.gga");
    ui.update(cx, |w, cx| w.input("фоТО/🪿", cx));
    ui.update(cx, |w, cx| {
        w.press("enter", cx);
        let view = ui.view.read(cx);
        assert!(view.focus.is_focused(w));
        assert_eq!(view.page.total, 1);
        assert_eq!(view.page.rows[view.selected].path, "Фото/🪿");
    });
    assert!(!cx.did_prompt_for_paths());
    ui.update(cx, |w, cx| w.press("enter", cx));
    let out = tempfile::tempdir().unwrap();
    cx.simulate_path_prompt_response(|options| {
        assert!(options.directories && !options.files);
        Some(vec![out.path().to_owned()])
    });
    cx.run_until_parked();
    assert!(out.path().join("Фото/🪿").is_file());
    assert_eq!(fs::read_dir(out.path()).unwrap().count(), 1);
}

#[gpui_kit::test]
fn dismissing_open_preserves_filter_and_detached_index_cannot_extract(cx: &mut TestAppContext) {
    let ui = Fixture::new(cx);
    ui.open(cx, "unicode.ggi");
    ui.update(cx, |w, cx| w.input("caf", cx));
    ui.update(cx, |w, cx| w.click("open", cx));
    cx.simulate_path_prompt_response(|_| None);
    cx.run_until_parked();
    ui.update(cx, |w, cx| {
        w.press("cmd-f", cx);
        let view = ui.view.read(cx);
        assert_eq!(view.filter.read(cx).value().as_ref(), "caf");
        assert_eq!(view.page.total, 2);
        w.press("down", cx);
        w.press("down", cx);
        assert_eq!(ui.view.read(cx).selected, 1);
        w.press("enter", cx);
    });
    assert!(!cx.did_prompt_for_paths());
    ui.open(cx, "single.gga");
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        assert!(view.filter.read(cx).value().is_empty());
        assert_eq!(view.page.rows[0].path, "a");
    });
}

#[gpui_kit::test]
fn ime_confirmation_and_candidate_navigation_keep_filter_focus(cx: &mut TestAppContext) {
    let ui = Fixture::new(cx);
    ui.open(cx, "unicode.gga");
    ui.update(cx, |w, cx| {
        let filter = ui.view.read(cx).filter.clone();
        let mut handler = ElementInputHandler::new(w.find("filter").bounds(), filter);
        handler.replace_and_mark_text_in_range(None, "東", Some(1..1), w, cx);
    });
    for key in ["down", "enter"] {
        ui.update(cx, |w, cx| {
            assert!(ui.view.read(cx).filter.read(cx).is_composing());
            w.press(key, cx);
            assert!(
                ui.view
                    .read(cx)
                    .filter
                    .read(cx)
                    .focus_handle(cx)
                    .is_focused(w)
            );
        });
    }
    assert!(!cx.did_prompt_for_paths());
    ui.update(cx, |w, cx| {
        let filter = ui.view.read(cx).filter.clone();
        let mut handler = ElementInputHandler::new(w.find("filter").bounds(), filter);
        handler.replace_text_in_range(None, "東京", w, cx);
    });
    ui.update(cx, |w, cx| {
        w.press("down", cx);
        let view = ui.view.read(cx);
        assert!(view.focus.is_focused(w));
        assert_eq!(view.page.total, 1);
        assert_eq!(view.page.rows[0].path, "東京");
    });
}

#[gpui_kit::test]
fn drop_and_click_extract_a_directory_without_overwriting(cx: &mut TestAppContext) {
    let ui = Fixture::new(cx);
    ui.drop_file(cx, vector("directories.gga"));
    let out = tempfile::tempdir().unwrap();
    let file = out.path().join("d/sub/a");
    for attempt in 0..2 {
        ui.update(cx, |w, cx| w.click("extract", cx));
        cx.simulate_path_prompt_response(|_| Some(vec![out.path().to_owned()]));
        cx.run_until_parked();
        assert!(file.is_file() && out.path().join("d/empty").is_dir());
        if attempt == 0 {
            fs::write(&file, b"preserved").unwrap();
        }
    }
    assert_eq!(fs::read(file).unwrap(), b"preserved");
    ui.update(cx, |_, cx| {
        assert!(
            ui.view
                .read(cx)
                .notice
                .as_ref()
                .unwrap()
                .contains("already exists")
        )
    });
}

#[gpui_kit::test]
fn cancel_only_affects_the_running_operation(cx: &mut TestAppContext) {
    let ui = Fixture::new(cx);
    let mut previous = None;
    ui.update(cx, |w, cx| {
        ui.view.update(cx, |view, cx| {
            view.run(Request::Open, vector("unicode.gga"), w, cx);
            let Some(Busy::Running { token, .. }) = &view.busy else {
                panic!()
            };
            previous = Some(token.clone());
        });
        w.press("cmd-o", cx);
        w.press("escape", cx);
    });
    assert!(!cx.did_prompt_for_paths());
    let old = previous.unwrap();
    assert!(old.check().is_err());
    ui.update(cx, |w, cx| {
        assert!(ui.view.read(cx).busy.is_none());
        ui.view.update(cx, |view, cx| {
            view.run(Request::Open, vector("single.gga"), w, cx)
        });
        old.cancel();
    });
    ui.update(cx, |w, cx| {
        let view = ui.view.read(cx);
        assert!(view.notice.is_none() && view.busy.is_none());
        assert_eq!(view.browser.as_ref().unwrap().name, "single.gga");
        assert!(view.filter.read(cx).focus_handle(cx).is_focused(w));
    });
}

#[gpui_kit::test]
fn failed_open_keeps_the_previous_filter_and_reports_the_error(cx: &mut TestAppContext) {
    let ui = Fixture::new(cx);
    ui.open(cx, "unicode.gga");
    ui.update(cx, |w, cx| w.input("caf", cx));
    ui.drop_file(cx, vector("invalid/footer.gga"));
    ui.update(cx, |w, cx| {
        let view = ui.view.read(cx);
        assert_eq!(view.browser.as_ref().unwrap().name, "unicode.gga");
        assert_eq!(view.page.total, 2);
        assert!(view.notice.as_ref().unwrap().contains("verify"));
        w.click("dismiss", cx);
        assert!(ui.view.read(cx).notice.is_none());
    });
}

#[gpui_kit::test]
fn paging_resets_selection_and_editing_the_filter_returns_to_page_one(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("files");
    fs::create_dir(&input).unwrap();
    for n in 0..101 {
        fs::write(input.join(format!("entry-{n:03}")), []).unwrap();
    }
    let path = dir.path().join("many.gga");
    let pack = gaga_app::PackOptions::new(input, &path);
    gaga_app::pack(&pack, &mut gaga_app::OperationContext::new(&mut |_| {})).unwrap();
    let ui = Fixture::new(cx);
    ui.drop_file(cx, path);
    ui.update(cx, |w, cx| {
        w.press("down", cx);
        w.press("end", cx);
        assert_eq!(ui.view.read(cx).selected, 99);
        w.press("pagedown", cx);
        let view = ui.view.read(cx);
        assert_eq!(view.selected, 0);
        assert_eq!(view.page.rows[0].path, "entry-100");
        w.click("previous", cx);
        assert_eq!(ui.view.read(cx).page.offset, 0);
        w.click("next", cx);
        assert_eq!(ui.view.read(cx).page.offset, 100);
        w.press("cmd-f", cx);
        w.input("002", cx);
    });
    ui.update(cx, |w, cx| {
        let view = ui.view.read(cx);
        assert!(view.filter.read(cx).focus_handle(cx).is_focused(w));
        assert_eq!(view.page.offset, 0);
        assert_eq!(view.page.total, 1);
        assert_eq!(view.page.rows[0].path, "entry-002");
    });
}

#[cfg(target_os = "macos")]
#[gpui_kit::test]
fn hiding_inspector_keeps_selection_and_extract_shortcut(cx: &mut TestAppContext) {
    let ui = Fixture::new(cx);
    ui.open(cx, "unicode.gga");
    ui.update(cx, |w, cx| w.input("caf", cx));
    ui.update(cx, |w, cx| {
        w.press("down", cx);
        w.press("down", cx);
        w.press("cmd-i", cx);
        assert!(w.try_find("extract").is_none());
        assert!(!ui.view.read(cx).inspector);
        assert_eq!(ui.view.read(cx).selected, 1);
        w.press("cmd-shift-e", cx);
    });
    cx.simulate_path_prompt_response(|options| {
        assert!(options.directories && !options.files);
        None
    });
    cx.run_until_parked();
    ui.update(cx, |w, cx| {
        w.click("toggle-inspector", cx);
        assert!(w.try_find("extract").is_some());
        assert_eq!(ui.view.read(cx).selected, 1);
        assert_eq!(ui.view.read(cx).page.total, 2);
    });
}

#[gpui_kit::test]
fn extraction_menu_requires_a_matching_archive_and_selection(cx: &mut TestAppContext) {
    use super::menu::ExtractSelection;
    let ui = Fixture::new(cx);
    ui.open(cx, "unicode.ggi");
    ui.update(cx, |w, cx| {
        assert!(!w.is_action_available(&ExtractSelection, cx))
    });
    ui.open(cx, "single.gga");
    ui.update(cx, |w, cx| {
        assert!(w.is_action_available(&ExtractSelection, cx));
        w.input("missing", cx);
    });
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        assert!(!w.is_action_available(&ExtractSelection, cx));
    });
}

#[gpui_kit::test]
fn choosing_a_path_locks_the_search_field(cx: &mut TestAppContext) {
    let ui = Fixture::new(cx);
    ui.open(cx, "unicode.gga");
    ui.update(cx, |w, cx| {
        w.click("open", cx);
        w.render_frame(cx);
        let view = ui.view.read(cx);
        assert!(matches!(view.busy, Some(Busy::Choosing)));
        assert!(!view.filter.read(cx).is_editable());
    });
    cx.simulate_path_prompt_response(|_| None);
    cx.run_until_parked();
    ui.update(cx, |_, cx| assert!(ui.view.read(cx).busy.is_none()));
}

#[gpui_kit::test]
fn filter_changes_are_ignored_while_an_operation_runs(cx: &mut TestAppContext) {
    let ui = Fixture::new(cx);
    ui.open(cx, "unicode.gga");
    ui.update(cx, |w, cx| w.input("caf", cx));
    ui.update(cx, |w, cx| {
        ui.view.update(cx, |view, cx| {
            view.run(Request::Open, vector("single.gga"), w, cx);
            let total = view.page.total;
            view.filter.update(cx, |filter, cx| {
                filter.set_value("missing", w, cx);
            });
            assert_eq!(view.page.total, total);
        });
    });
}

#[gpui_kit::test]
fn modified_navigation_does_not_select_or_extract(cx: &mut TestAppContext) {
    let ui = Fixture::new(cx);
    ui.open(cx, "unicode.gga");
    ui.update(cx, |w, cx| {
        w.press("shift-down", cx);
        let view = ui.view.read(cx);
        assert!(!view.focus.is_focused(w));
        assert!(view.filter.read(cx).focus_handle(cx).is_focused(w));
    });
    ui.update(cx, |w, cx| {
        w.press("down", cx);
        assert!(ui.view.read(cx).focus.is_focused(w));
        w.press("shift-enter", cx);
        w.press("cmd-enter", cx);
    });
    assert!(!cx.did_prompt_for_paths());
}

#[gpui_kit::test]
fn appearance_changes_keep_the_open_archive_and_search(cx: &mut TestAppContext) {
    use gpui_kit::{WindowAppearance, component::ActiveTheme as _};
    let ui = Fixture::new(cx);
    ui.open(cx, "unicode.gga");
    ui.update(cx, |w, cx| w.input("東京", cx));
    for (mode, dark) in [
        (WindowAppearance::Dark, true),
        (WindowAppearance::Light, false),
    ] {
        ui.update(cx, |w, cx| {
            super::view::set_appearance(mode, cx);
            w.render_frame(cx);
            assert_eq!(cx.theme().is_dark(), dark);
            let view = ui.view.read(cx);
            assert_eq!(view.page.total, 1);
            assert_eq!(view.page.rows[0].path, "東京");
            assert!(view.filter.read(cx).focus_handle(cx).is_focused(w));
        });
    }
}
