//! Drive the same GPUI view, key handlers and path prompts as the native app.
use super::{Busy, CreateOptions, Desktop, Request};
use gaga_app::{Compression, JobPhase, OperationContext, PackJobs, PackOptions, Pairing};
use gpui_kit::{
    AnyWindowHandle, App, AppContext, Context, ElementInputHandler, Entity, ExternalPaths,
    FileDropEvent, Focusable, InputHandler, PlatformInput, TestAppContext, Window, point, px, size,
};
use gpui_kit::{base::Root, test::TestWindowExt};
use std::{
    fs,
    path::{Path, PathBuf},
};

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
fn new_archive_packs_a_folder_and_opens_the_result(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("note.txt"), "archived").unwrap();
    let destination = root.path().join("created.gga");
    let ui = Fixture::new(cx);
    ui.update(cx, |w, cx| w.press("cmd-n", cx));
    cx.simulate_path_prompt_response(|options| {
        assert!(options.files && options.directories && !options.multiple);
        Some(vec![source.clone()])
    });
    cx.run_until_parked();
    ui.update(cx, |w, cx| {
        assert_eq!(
            ui.view
                .read(cx)
                .create_options
                .as_ref()
                .unwrap()
                .compression,
            Compression::Auto
        );
        w.click("create-destination", cx);
    });
    let expected = destination.clone();
    cx.simulate_new_path_selection(|directory| {
        assert_eq!(directory, root.path());
        Some(expected)
    });
    cx.run_until_parked();
    assert!(destination.is_file());
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let view = ui.view.read(cx);
        assert!(view.busy.is_none());
        assert_eq!(view.browser.as_ref().unwrap().name, "created.gga");
        assert_eq!(view.page.rows[0].path, "note.txt");
        assert!(view.notice.as_ref().unwrap().contains("Created"));
        assert!(view.filter.read(cx).focus_handle(cx).is_focused(w));
    });
}

#[gpui_kit::test]
fn dropping_a_folder_creates_an_archive_with_a_gga_extension(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("note.txt"), "archived").unwrap();
    let destination = root.path().join("created");
    let ui = Fixture::new(cx);
    ui.drop_file(cx, source);
    ui.update(cx, |w, cx| w.click("create-destination", cx));
    let expected = destination.clone();
    cx.simulate_new_path_selection(|_| Some(expected));
    cx.run_until_parked();
    assert!(root.path().join("created.gga").is_file());
    ui.update(cx, |_, cx| {
        assert_eq!(
            ui.view.read(cx).browser.as_ref().unwrap().name,
            "created.gga"
        );
    });
}

#[gpui_kit::test]
fn creation_options_apply_compression_and_external_index(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("note.txt"), "archived").unwrap();
    let destination = root.path().join("packed.gga");
    let ui = Fixture::new(cx);
    ui.update(cx, |w, cx| w.press("cmd-n", cx));
    cx.simulate_path_prompt_response(|_| Some(vec![source.clone()]));
    cx.run_until_parked();
    ui.update(cx, |w, cx| {
        w.click("compression-store", cx);
        w.click("external-index", cx);
        let options = ui.view.read(cx).create_options.clone().unwrap();
        assert_eq!(options.compression, Compression::Store);
        assert!(options.external_index);
        w.click("create-destination", cx);
    });
    cx.simulate_new_path_selection(|_| Some(destination.clone()));
    cx.run_until_parked();
    assert!(destination.is_file());
    assert!(root.path().join("packed.ggi").is_file());
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        assert!(view.busy.is_none());
        assert_eq!(
            view.browser.as_ref().unwrap().report.pairing,
            Pairing::Matched
        );
        assert!(!view.page.rows[0].compressed);
    });
}

#[gpui_kit::test]
fn resumable_option_creates_a_completed_pack_job(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("note.txt"), "archived").unwrap();
    let destination = root.path().join("resumable.gga");
    let jobs_dir = root.path().join("jobs");
    let ui = Fixture::new(cx);
    let target_jobs = jobs_dir.clone();
    ui.update(cx, |_, cx| {
        ui.view
            .update(cx, |view, _| view.jobs_dir = Some(target_jobs));
    });
    ui.update(cx, |w, cx| w.press("cmd-n", cx));
    cx.simulate_path_prompt_response(|_| Some(vec![source.clone()]));
    cx.run_until_parked();
    ui.update(cx, |w, cx| {
        w.click("resumable", cx);
        assert!(ui.view.read(cx).create_options.as_ref().unwrap().resumable);
        w.click("create-destination", cx);
    });
    cx.simulate_new_path_selection(|_| Some(destination.clone()));
    cx.run_until_parked();
    assert!(destination.is_file());
    let store = PackJobs::new(&jobs_dir).unwrap();
    let jobs = store.list().unwrap();
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].phase, JobPhase::Completed);
    assert_eq!(jobs[0].destination, destination.canonicalize().unwrap());
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        assert!(view.busy.is_none());
        assert_eq!(view.browser.as_ref().unwrap().name, "resumable.gga");
        assert_eq!(view.page.rows[0].path, "note.txt");
        assert!(view.notice.as_ref().unwrap().contains("Created"));
    });
}

#[gpui_kit::test]
fn resumable_creation_requires_a_job_store(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    fs::create_dir(&source).unwrap();
    let ui = Fixture::new(cx);
    ui.update(cx, |_, cx| {
        ui.view.update(cx, |view, _| view.jobs_dir = None);
    });
    ui.update(cx, |w, cx| w.press("cmd-n", cx));
    cx.simulate_path_prompt_response(|_| Some(vec![source.clone()]));
    cx.run_until_parked();
    ui.update(cx, |w, cx| {
        w.click("resumable", cx);
        assert!(!ui.view.read(cx).create_options.as_ref().unwrap().resumable);
    });
    ui.update(cx, |_, cx| {
        ui.view.update(cx, |view, _| {
            view.create_options.as_mut().unwrap().resumable = true;
        });
    });
    ui.update(cx, |w, cx| w.click("create-destination", cx));
    assert!(!cx.did_prompt_for_new_path());
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        assert!(view.busy.is_none());
        assert!(
            view.create_options
                .as_ref()
                .unwrap()
                .error
                .as_ref()
                .unwrap()
                .contains("GAGA_JOBS_DIR")
        );
    });
}

#[gpui_kit::test]
fn cancelling_resumable_creation_before_job_reports_it(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("note.txt"), "archived").unwrap();
    let destination = root.path().join("cancelled.gga");
    let jobs_dir = root.path().join("jobs");
    let ui = Fixture::new(cx);
    let target_jobs = jobs_dir.clone();
    ui.update(cx, |_, cx| {
        ui.view
            .update(cx, |view, _| view.jobs_dir = Some(target_jobs));
    });
    ui.update(cx, |w, cx| {
        ui.view.update(cx, |view, cx| {
            let mut options = CreateOptions::new(source.clone());
            options.resumable = true;
            view.run(Request::Create { options }, destination.clone(), w, cx);
        });
        w.press("escape", cx);
    });
    assert!(!destination.exists());
    assert!(PackJobs::new(&jobs_dir).unwrap().list().unwrap().is_empty());
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        assert!(view.busy.is_none());
        assert!(
            view.notice
                .as_ref()
                .unwrap()
                .contains("before a resumable job was created")
        );
    });
}

#[test]
fn create_job_error_notice_avoids_double_period() {
    let notice = super::create_job_error_notice(
        "archive.gga",
        "p-0123456789abcdefghij",
        "The source changed.",
    );
    assert!(notice.ends_with("remains in Jobs."));
    assert!(!notice.contains(".."));
}

#[gpui_kit::test]
fn zstandard_option_compresses_entries(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("note.txt"), "archived archived archived").unwrap();
    let destination = root.path().join("compressed.gga");
    let ui = Fixture::new(cx);
    ui.update(cx, |w, cx| w.press("cmd-n", cx));
    cx.simulate_path_prompt_response(|_| Some(vec![source.clone()]));
    cx.run_until_parked();
    ui.update(cx, |w, cx| {
        w.click("compression-zstd", cx);
        assert_eq!(
            ui.view
                .read(cx)
                .create_options
                .as_ref()
                .unwrap()
                .compression,
            Compression::Zstandard
        );
        w.click("create-destination", cx);
    });
    cx.simulate_new_path_selection(|_| Some(destination.clone()));
    cx.run_until_parked();
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        assert!(view.busy.is_none());
        assert!(view.page.rows[0].compressed);
    });
}

#[gpui_kit::test]
fn cancelling_archive_pickers_preserves_the_open_archive(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    fs::create_dir(&source).unwrap();
    let ui = Fixture::new(cx);
    ui.open(cx, "unicode.gga");
    ui.update(cx, |w, cx| w.input("caf", cx));
    ui.update(cx, |w, cx| {
        w.press("down", cx);
        w.press("down", cx);
        assert_eq!(ui.view.read(cx).selected, 1);
        w.press("cmd-n", cx);
    });
    cx.simulate_path_prompt_response(|_| None);
    cx.run_until_parked();
    ui.update(cx, |w, cx| {
        let view = ui.view.read(cx);
        assert!(view.busy.is_none());
        assert_eq!(view.browser.as_ref().unwrap().name, "unicode.gga");
        assert_eq!(view.page.total, 2);
        assert_eq!(view.selected, 1);
        assert_eq!(view.filter.read(cx).value().as_ref(), "caf");
        assert!(view.focus.is_focused(w));
    });
    ui.update(cx, |w, cx| w.press("cmd-n", cx));
    cx.simulate_path_prompt_response(|_| Some(vec![source.clone()]));
    cx.run_until_parked();
    ui.update(cx, |w, cx| {
        assert!(ui.view.read(cx).create_options.is_some());
        w.click("create-destination", cx);
    });
    cx.simulate_new_path_selection(|_| None);
    cx.run_until_parked();
    ui.update(cx, |w, cx| {
        let view = ui.view.read(cx);
        assert!(view.busy.is_none());
        assert!(view.create_options.is_some());
        assert_eq!(view.browser.as_ref().unwrap().name, "unicode.gga");
        assert_eq!(view.page.total, 2);
        assert_eq!(view.selected, 1);
        assert_eq!(view.filter.read(cx).value().as_ref(), "caf");
        w.click("create-cancel", cx);
    });
    ui.update(cx, |w, cx| {
        let view = ui.view.read(cx);
        assert!(view.busy.is_none());
        assert!(view.create_options.is_none());
        assert_eq!(view.browser.as_ref().unwrap().name, "unicode.gga");
        assert_eq!(view.page.total, 2);
        assert_eq!(view.selected, 1);
        assert_eq!(view.filter.read(cx).value().as_ref(), "caf");
        assert!(view.filter.read(cx).focus_handle(cx).is_focused(w));
    });
}

#[gpui_kit::test]
fn new_archive_can_pack_a_single_file(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("report.txt");
    fs::write(&source, "report").unwrap();
    let destination = root.path().join("report.gga");
    let ui = Fixture::new(cx);
    ui.update(cx, |w, cx| w.press("cmd-n", cx));
    cx.simulate_path_prompt_response(|options| {
        assert!(options.files && options.directories);
        Some(vec![source.clone()])
    });
    cx.run_until_parked();
    ui.update(cx, |w, cx| w.click("create-destination", cx));
    cx.simulate_new_path_selection(|directory| {
        assert_eq!(directory, root.path());
        Some(destination.clone())
    });
    cx.run_until_parked();
    assert!(destination.is_file());
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        assert!(view.busy.is_none());
        assert_eq!(view.browser.as_ref().unwrap().name, "report.gga");
        assert_eq!(view.page.rows.len(), 1);
        assert_eq!(view.page.rows[0].path, "report.txt");
        let notice = view.notice.as_ref().unwrap();
        assert!(notice.contains("Created report.gga"));
        assert!(notice.contains("1 item ·"));
    });
}

#[gpui_kit::test]
fn existing_destination_is_not_overwritten(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("note.txt"), "archived").unwrap();
    let existing = root.path().join("created.gga");
    fs::write(&existing, b"keep").unwrap();
    let ui = Fixture::new(cx);
    ui.update(cx, |w, cx| w.press("cmd-n", cx));
    cx.simulate_path_prompt_response(|_| Some(vec![source.clone()]));
    cx.run_until_parked();
    ui.update(cx, |w, cx| w.click("create-destination", cx));
    cx.simulate_new_path_selection(|_| Some(root.path().join("created")));
    cx.run_until_parked();
    assert_eq!(fs::read(&existing).unwrap(), b"keep");
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        assert!(view.busy.is_none());
        assert!(
            view.notice
                .as_ref()
                .unwrap()
                .contains("will not be overwritten")
        );
    });
}

#[gpui_kit::test]
fn failed_open_after_creation_keeps_the_previous_view(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("report.txt");
    fs::write(&source, "report").unwrap();
    let destination = root.path().join("report.gga");
    fs::copy(vector("unicode.ggi"), root.path().join("report.ggi")).unwrap();
    let ui = Fixture::new(cx);
    ui.open(cx, "unicode.gga");
    ui.update(cx, |w, cx| w.input("caf", cx));
    ui.update(cx, |w, cx| {
        w.press("down", cx);
        w.press("down", cx);
        assert_eq!(ui.view.read(cx).selected, 1);
        w.press("cmd-n", cx);
    });
    cx.simulate_path_prompt_response(|_| Some(vec![source.clone()]));
    cx.run_until_parked();
    ui.update(cx, |w, cx| w.click("create-destination", cx));
    cx.simulate_new_path_selection(|_| Some(destination.clone()));
    cx.run_until_parked();
    assert!(destination.is_file());
    ui.update(cx, |w, cx| {
        let view = ui.view.read(cx);
        assert!(view.busy.is_none());
        assert_eq!(view.browser.as_ref().unwrap().name, "unicode.gga");
        assert_eq!(view.page.total, 2);
        assert_eq!(view.selected, 1);
        assert_eq!(view.filter.read(cx).value().as_ref(), "caf");
        assert!(view.filter.read(cx).focus_handle(cx).is_focused(w));
        let notice = view.notice.as_ref().unwrap();
        assert!(notice.contains("Created report.gga"));
        assert!(notice.contains("Could not open it:"));
    });
}

#[gpui_kit::test]
fn cancelling_archive_creation_leaves_no_output(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("note.txt"), "archived").unwrap();
    let destination = root.path().join("cancelled.gga");
    let ui = Fixture::new(cx);
    ui.update(cx, |w, cx| {
        ui.view.update(cx, |view, cx| {
            view.run(
                Request::Create {
                    options: CreateOptions::new(source.clone()),
                },
                destination.clone(),
                w,
                cx,
            );
            assert!(matches!(view.busy, Some(Busy::Running { .. })));
        });
        w.press("escape", cx);
    });
    assert!(!destination.exists());
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        assert!(view.busy.is_none());
        assert!(!destination.exists());
        assert!(view.notice.as_ref().unwrap().contains("cancelled"));
    });
}

fn seed_pack_job(root: &Path) -> (PackJobs, String, PathBuf) {
    let jobs_dir = root.join("jobs");
    let source = root.join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("note.txt"), "archived").unwrap();
    let destination = root.join("job.gga");
    let store = PackJobs::new(&jobs_dir).unwrap();
    let mut ignore = |_| {};
    let ctx = &mut OperationContext::new(&mut ignore);
    let id = store
        .create_pack(&PackOptions::new(&source, &destination), ctx)
        .unwrap();
    (store, id, destination)
}

fn open_jobs_panel(ui: &Fixture, cx: &mut TestAppContext, jobs_dir: &Path) {
    let jobs_dir = jobs_dir.to_path_buf();
    ui.update(cx, |_, cx| {
        ui.view.update(cx, |view, _| view.jobs_dir = Some(jobs_dir));
    });
    ui.update(cx, |w, cx| w.press("cmd-j", cx));
}

#[gpui_kit::test]
fn jobs_panel_resumes_and_completes_a_local_pack_job(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let (store, id, destination) = seed_pack_job(root.path());
    let ui = Fixture::new(cx);
    open_jobs_panel(&ui, cx, &root.path().join("jobs"));
    ui.update(cx, |w, cx| {
        {
            let view = ui.view.read(cx);
            let panel = view.jobs.as_ref().unwrap();
            assert!(panel.loaded);
            assert_eq!(panel.jobs.len(), 1);
            assert_eq!(panel.jobs[0].id, id);
            assert_eq!(panel.jobs[0].phase, JobPhase::Writing);
            assert!(!panel.jobs[0].running);
            assert!(panel.load_error.is_none());
            assert!(panel.action_error.is_none());
        }
        w.click(format!("job-resume-{id}"), cx);
    });
    cx.run_until_parked();
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        let panel = view.jobs.as_ref().unwrap();
        assert!(view.resuming_jobs.is_empty());
        assert_eq!(panel.jobs[0].phase, JobPhase::Completed);
        assert!(panel.load_error.is_none());
        assert!(panel.action_error.is_none());
    });
    assert!(destination.is_file());
    assert_eq!(store.status(&id).unwrap().phase, JobPhase::Completed);
}

#[gpui_kit::test]
fn jobs_panel_cancels_an_idle_job(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let (store, id, destination) = seed_pack_job(root.path());
    let ui = Fixture::new(cx);
    open_jobs_panel(&ui, cx, &root.path().join("jobs"));
    ui.update(cx, |w, cx| {
        w.click(format!("job-cancel-{id}"), cx);
    });
    cx.run_until_parked();
    assert!(!destination.exists());
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        let panel = view.jobs.as_ref().unwrap();
        assert!(panel.pending.is_none());
        assert_eq!(panel.jobs[0].phase, JobPhase::Cancelled);
        assert!(panel.load_error.is_none());
        assert!(panel.action_error.is_none());
    });
    assert_eq!(store.status(&id).unwrap().phase, JobPhase::Cancelled);
}

#[gpui_kit::test]
fn jobs_panel_pauses_a_running_job(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let (store, id, destination) = seed_pack_job(root.path());
    let lock_path = root
        .path()
        .join("jobs")
        .join(format!(".gaga-pack-{id}"))
        .join("worker.lock");
    let worker = fs::File::options()
        .read(true)
        .write(true)
        .open(lock_path)
        .unwrap();
    worker.try_lock().unwrap();
    let ui = Fixture::new(cx);
    open_jobs_panel(&ui, cx, &root.path().join("jobs"));
    ui.update(cx, |w, cx| {
        assert!(ui.view.read(cx).jobs.as_ref().unwrap().jobs[0].running);
        w.click(format!("job-pause-{id}"), cx);
    });
    cx.run_until_parked();
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        let panel = view.jobs.as_ref().unwrap();
        assert!(panel.pending.is_none());
        assert!(panel.jobs[0].running);
        assert!(panel.jobs[0].pause_requested);
        assert!(panel.load_error.is_none());
        assert!(panel.action_error.is_none());
    });
    assert!(store.status(&id).unwrap().pause_requested);
    drop(worker);
    ui.update(cx, |w, cx| w.click("jobs-refresh", cx));
    cx.run_until_parked();
    ui.update(cx, |w, cx| {
        {
            let view = ui.view.read(cx);
            let panel = view.jobs.as_ref().unwrap();
            assert!(!panel.jobs[0].running);
            assert!(panel.jobs[0].pause_requested);
        }
        w.click(format!("job-resume-{id}"), cx);
    });
    cx.run_until_parked();
    assert!(destination.is_file());
    assert_eq!(store.status(&id).unwrap().phase, JobPhase::Completed);
}

#[gpui_kit::test]
fn jobs_panel_keeps_action_errors_after_refresh(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let (store, id, destination) = seed_pack_job(root.path());
    fs::write(&destination, b"keep").unwrap();
    let ui = Fixture::new(cx);
    open_jobs_panel(&ui, cx, &root.path().join("jobs"));
    ui.update(cx, |w, cx| {
        w.click(format!("job-resume-{id}"), cx);
    });
    cx.run_until_parked();
    assert_eq!(fs::read(&destination).unwrap(), b"keep");
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        let panel = view.jobs.as_ref().unwrap();
        assert!(view.resuming_jobs.is_empty());
        assert_eq!(panel.jobs[0].phase, JobPhase::Writing);
        assert!(
            panel
                .action_error
                .as_ref()
                .unwrap()
                .contains("will not be overwritten")
        );
        assert!(panel.load_error.is_none());
    });
    assert_eq!(store.status(&id).unwrap().phase, JobPhase::Writing);
}

#[gpui_kit::test]
fn jobs_panel_reports_a_missing_store(cx: &mut TestAppContext) {
    let ui = Fixture::new(cx);
    ui.update(cx, |_, cx| {
        ui.view.update(cx, |view, _| view.jobs_dir = None);
    });
    ui.update(cx, |w, cx| w.press("cmd-j", cx));
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        let panel = view.jobs.as_ref().unwrap();
        assert!(panel.loaded);
        assert!(panel.jobs.is_empty());
        assert!(panel.load_error.as_ref().unwrap().contains("GAGA_JOBS_DIR"));
        assert!(panel.action_error.is_none());
    });
}

#[gpui_kit::test]
fn modal_panels_lock_the_filter_and_escape_restores_it(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    fs::create_dir(&source).unwrap();
    let ui = Fixture::new(cx);
    ui.open(cx, "unicode.gga");
    ui.update(cx, |w, cx| w.input("caf", cx));
    ui.update(cx, |w, cx| w.press("cmd-n", cx));
    cx.simulate_path_prompt_response(|_| Some(vec![source.clone()]));
    cx.run_until_parked();
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let view = ui.view.read(cx);
        assert!(view.create_options.is_some());
        assert!(!view.filter.read(cx).is_editable());
        assert!(view.focus.is_focused(w));
        w.press("escape", cx);
    });
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let view = ui.view.read(cx);
        assert!(view.create_options.is_none());
        assert_eq!(view.filter.read(cx).value().as_ref(), "caf");
        assert!(view.filter.read(cx).is_editable());
        assert!(view.filter.read(cx).focus_handle(cx).is_focused(w));
    });
    let jobs = root.path().join("jobs");
    ui.update(cx, |_, cx| {
        ui.view.update(cx, |view, _| view.jobs_dir = Some(jobs));
    });
    ui.update(cx, |w, cx| w.press("cmd-j", cx));
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let view = ui.view.read(cx);
        assert!(view.jobs.is_some());
        assert!(!view.filter.read(cx).is_editable());
        assert!(view.focus.is_focused(w));
        w.press("escape", cx);
    });
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let view = ui.view.read(cx);
        assert!(view.jobs.is_none());
        assert_eq!(view.filter.read(cx).value().as_ref(), "caf");
        assert!(view.filter.read(cx).is_editable());
        assert!(view.filter.read(cx).focus_handle(cx).is_focused(w));
    });
}

#[test]
fn job_controls_refuse_cancel_after_cleanup_starts() {
    use super::view::job_controls;
    let mut job = gaga_app::PackJobStatus {
        id: "p-0123456789abcdefghij".into(),
        phase: JobPhase::Cleanup,
        running: false,
        pause_requested: false,
        completed_entries: 1,
        total_entries: 1,
        durable_bytes: 32,
        destination: PathBuf::from("/tmp/archive.gga"),
    };
    let (can_pause, can_resume, can_cancel) = job_controls(&job, false, false);
    assert!(!can_pause);
    assert!(can_resume);
    assert!(!can_cancel);
    job.phase = JobPhase::Writing;
    job.running = true;
    assert!(job_controls(&job, false, false).0);
    job.pause_requested = true;
    assert!(!job_controls(&job, false, false).0);
}

#[gpui_kit::test]
fn multiple_selection_extracts_checked_entries(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let input = root.path().join("input");
    fs::create_dir(&input).unwrap();
    for name in ["alpha.txt", "beta.txt", "gamma.txt"] {
        fs::write(input.join(name), name).unwrap();
    }
    let archive = root.path().join("multi.gga");
    let mut ignore = |_| {};
    let mut ctx = OperationContext::new(&mut ignore);
    gaga_app::pack(&gaga_app::PackOptions::new(&input, &archive), &mut ctx).unwrap();
    let ui = Fixture::new(cx);
    ui.drop_file(cx, archive);
    ui.update(cx, |w, cx| {
        w.press("down", cx);
        w.press("space", cx);
        w.press("down", cx);
        w.press("space", cx);
        let view = ui.view.read(cx);
        assert_eq!(view.checked.len(), 2);
        assert_eq!(view.selected, 1);
        assert!(view.has_selection());
        w.click("extract", cx);
    });
    let out = tempfile::tempdir().unwrap();
    let target = out.path().to_path_buf();
    cx.simulate_path_prompt_response(move |options| {
        assert!(options.directories && !options.files);
        Some(vec![target])
    });
    cx.run_until_parked();
    assert_eq!(
        fs::read_to_string(out.path().join("alpha.txt")).unwrap(),
        "alpha.txt"
    );
    assert_eq!(
        fs::read_to_string(out.path().join("beta.txt")).unwrap(),
        "beta.txt"
    );
    assert!(!out.path().join("gamma.txt").exists());
    ui.update(cx, |_, cx| {
        assert!(
            ui.view
                .read(cx)
                .notice
                .as_ref()
                .unwrap()
                .contains("2 files extracted")
        );
    });
}

#[gpui_kit::test]
fn shift_range_and_select_all_build_page_selection(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let input = root.path().join("input");
    fs::create_dir(&input).unwrap();
    for name in ["a", "b", "c", "d"] {
        fs::write(input.join(name), name).unwrap();
    }
    let archive = root.path().join("range.gga");
    let mut ignore = |_| {};
    let mut ctx = OperationContext::new(&mut ignore);
    gaga_app::pack(&gaga_app::PackOptions::new(&input, &archive), &mut ctx).unwrap();
    let ui = Fixture::new(cx);
    ui.drop_file(cx, archive);
    ui.update(cx, |w, cx| {
        w.press("cmd-a", cx);
        assert!(ui.view.read(cx).checked.is_empty());
        w.press("down", cx);
        w.press("shift-down", cx);
        w.press("shift-down", cx);
        let view = ui.view.read(cx);
        assert_eq!(view.selected, 2);
        assert_eq!(view.checked.len(), 3);
        w.press("escape", cx);
        assert!(ui.view.read(cx).checked.is_empty());
        w.press("space", cx);
        assert_eq!(ui.view.read(cx).checked.len(), 1);
        w.press("space", cx);
        assert!(ui.view.read(cx).checked.is_empty());
        w.press("cmd-a", cx);
        assert_eq!(ui.view.read(cx).checked.len(), 4);
        assert_eq!(ui.view.read(cx).selected, 2);
    });
}

#[gpui_kit::test]
fn pointer_modifiers_toggle_and_extend_selection(cx: &mut TestAppContext) {
    use gpui_kit::Modifiers;
    let root = tempfile::tempdir().unwrap();
    let input = root.path().join("input");
    fs::create_dir(&input).unwrap();
    for name in ["a", "b", "c", "d"] {
        fs::write(input.join(name), name).unwrap();
    }
    let archive = root.path().join("clicks.gga");
    let mut ignore = |_| {};
    let mut ctx = OperationContext::new(&mut ignore);
    gaga_app::pack(&gaga_app::PackOptions::new(&input, &archive), &mut ctx).unwrap();
    let ui = Fixture::new(cx);
    ui.drop_file(cx, archive);
    let secondary = Modifiers {
        platform: cfg!(target_os = "macos"),
        control: !cfg!(target_os = "macos"),
        ..Default::default()
    };
    ui.update(cx, |w, cx| {
        ui.view.update(cx, |view, cx| {
            view.click_select(0, Modifiers::default(), w, cx)
        });
        assert!(ui.view.read(cx).checked.is_empty());
        ui.view
            .update(cx, |view, cx| view.click_select(2, secondary, w, cx));
        let view = ui.view.read(cx);
        assert_eq!(view.checked.len(), 2);
        assert!(view.checked.contains(&0));
        assert!(view.checked.contains(&2));
        ui.view.update(cx, |view, cx| {
            view.click_select(
                1,
                Modifiers {
                    shift: true,
                    ..Default::default()
                },
                w,
                cx,
            );
        });
        assert_eq!(ui.view.read(cx).checked.len(), 3);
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

#[test]
fn archive_path_helpers_normalize_destination_and_directory() {
    use super::{archive_destination, destination_directory, suggested_archive_name};
    use std::path::Path;
    assert_eq!(
        suggested_archive_name(Path::new("/tmp/photos")),
        "photos.gga"
    );
    assert_eq!(
        archive_destination(PathBuf::from("/tmp/backup")),
        PathBuf::from("/tmp/backup.gga")
    );
    assert_eq!(
        archive_destination(PathBuf::from("/tmp/backup.GGA")),
        PathBuf::from("/tmp/backup.gga")
    );
    assert_eq!(
        archive_destination(PathBuf::from("/tmp/backup.")),
        PathBuf::from("/tmp/backup.gga")
    );
    assert_eq!(
        archive_destination(PathBuf::from("/tmp/backup.gga")),
        PathBuf::from("/tmp/backup.gga")
    );
    assert_eq!(
        archive_destination(PathBuf::from("/tmp/folder/")),
        PathBuf::from("/tmp/folder.gga")
    );
    assert_eq!(
        destination_directory(Path::new("/tmp/photos")),
        PathBuf::from("/tmp")
    );
    assert_eq!(
        destination_directory(Path::new("photos")),
        std::env::current_dir().unwrap()
    );
    assert_eq!(
        destination_directory(Path::new("/")),
        std::env::current_dir().unwrap()
    );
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
