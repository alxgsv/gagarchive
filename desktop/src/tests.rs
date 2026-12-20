//! Drive the same GPUI view, key handlers and path prompts as the native app.
use super::{Busy, CreateOptions, Desktop, Request};
use gaga_app::{
    Compression, JobPhase, OperationContext, PackJobs, PackOptions, Pairing,
    s3::{
        ArchiveClass, AwsOptions, JobStatus as UploadJobStatus, TransferOptions, UploadJobOptions,
        UploadJobs,
    },
};
use gpui_kit::{
    AnyWindowHandle, App, AppContext, Context, ElementInputHandler, Entity, ExternalPaths,
    FileDropEvent, Focusable, InputHandler, PlatformInput, TestAppContext, Window, point, px, size,
};
use gpui_kit::{
    base::Root,
    test::{TestQueryExt, TestWindowExt},
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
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
        Self::new_sized(cx, 900., 600.)
    }

    fn new_sized(cx: &mut TestAppContext, width: f32, height: f32) -> Self {
        cx.update(gpui_kit::init);
        cx.update(super::view::init_theme);
        cx.update(super::menu::init);
        let mut content = None;
        let handle = cx.open_window(
            size(px(width), px(height)),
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
fn s3_creation_estimates_then_uploads_standard_archive_and_opens_it(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("note.txt"), "archived").unwrap();
    let server = crate::test_support::upload_fixture::Server::start();
    let client = crate::test_support::upload_client(&server);
    let ui = Fixture::new_sized(cx, 1000., 900.);
    let mut seen = None;
    ui.update(cx, |_, cx| {
        ui.view.update(cx, |view, _| {
            seen = Some(install_s3_client_recording(view, client));
        });
    });
    open_new_archive_for(&ui, cx, &source);
    configure_s3_creation(
        &ui,
        cx,
        "s3://photos/created.gga",
        Some("backup"),
        Some("eu-north-1"),
    );
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        w.click("storage-standard", cx);
        w.render_frame(cx);
        w.click("create-destination", cx);
    });
    cx.run_until_parked();
    assert!(server.state.lock().unwrap().events.is_empty());
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let view = ui.view.read(cx);
        assert!(view.busy.is_none());
        let options = view.create_options.as_ref().unwrap();
        let estimate = options.s3_estimate.as_ref().unwrap();
        assert_eq!(estimate.archive(), "s3://photos/created.gga");
        assert_eq!(estimate.index(), "s3://photos/created.ggi");
        assert_eq!(estimate.storage_class, ArchiveClass::Standard);
        assert!(estimate.max_archive_bytes > 0);
        assert!(estimate.max_index_bytes > 0);
        assert!(estimate.part_bytes >= 5 << 20);
        assert!(estimate.scratch_bytes > 0);
        assert_eq!(estimate.stage_prefix, "s3://photos/.gaga/jobs/");
        assert!(!options.resumable);
        w.click("compression-store", cx);
        assert!(
            ui.view
                .read(cx)
                .create_options
                .as_ref()
                .unwrap()
                .s3_estimate
                .is_none()
        );
        w.click("compression-auto", cx);
        w.render_frame(cx);
        w.click("create-destination", cx);
    });
    cx.run_until_parked();
    assert!(server.state.lock().unwrap().events.is_empty());
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let view = ui.view.read(cx);
        assert!(view.create_options.as_ref().unwrap().s3_estimate.is_some());
        w.click("create-destination", cx);
    });
    cx.run_until_parked();
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let view = ui.view.read(cx);
        assert!(view.busy.is_none());
        assert!(view.create_options.is_none());
        let browser = view.browser.as_ref().unwrap();
        assert_eq!(browser.name, "s3://photos/created.gga");
        assert_eq!(browser.report.pairing, Pairing::Embedded);
        assert_eq!(view.page.rows[0].path, "note.txt");
        let notice = view.notice.as_ref().unwrap();
        assert!(
            notice.contains("Created s3://photos/created.gga"),
            "{notice}"
        );
        assert!(notice.contains("Standard"), "{notice}");
        assert!(view.filter.read(cx).focus_handle(cx).is_focused(w));
    });
    let state = server.state.lock().unwrap();
    assert!(state.objects.contains_key("created.gga"));
    assert!(state.objects.contains_key("created.ggi"));
    assert!(
        state.objects["created.gga"]
            .headers
            .contains("x-amz-storage-class: STANDARD")
    );
    assert!(
        state.objects["created.ggi"]
            .headers
            .contains("x-amz-storage-class: STANDARD")
    );
    drop(state);
    let seen = seen.unwrap().lock().unwrap().clone();
    assert_eq!(seen.len(), 3);
    assert!(
        seen.iter().all(|aws| {
            aws.profile.as_deref() == Some("backup") && aws.region.as_deref() == Some("eu-north-1")
        }),
        "{seen:?}"
    );
}

#[gpui_kit::test]
fn s3_creation_defaults_to_deep_archive_and_opens_its_index(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("deep");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("cold.txt"), "cold").unwrap();
    let server = crate::test_support::upload_fixture::Server::start();
    let client = crate::test_support::upload_client(&server);
    let ui = Fixture::new_sized(cx, 1000., 900.);
    ui.update(cx, |_, cx| {
        ui.view
            .update(cx, |view, _| install_s3_client(view, client));
    });
    open_new_archive_for(&ui, cx, &source);
    configure_s3_creation(&ui, cx, "s3://photos/cold.gga", None, None);
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        w.click("create-destination", cx);
    });
    cx.run_until_parked();
    assert!(server.state.lock().unwrap().events.is_empty());
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let view = ui.view.read(cx);
        let options = view.create_options.as_ref().unwrap();
        let estimate = options.s3_estimate.as_ref().unwrap();
        assert_eq!(estimate.storage_class, ArchiveClass::DeepArchive);
        w.click("create-destination", cx);
    });
    cx.run_until_parked();
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let view = ui.view.read(cx);
        assert!(view.busy.is_none());
        let browser = view.browser.as_ref().unwrap();
        assert_eq!(browser.name, "s3://photos/cold.ggi");
        assert_eq!(browser.report.pairing, Pairing::Unchecked);
        assert_eq!(view.page.rows[0].path, "cold.txt");
        assert!(!view.can_extract());
        let notice = view.notice.as_ref().unwrap();
        assert!(notice.contains("Created s3://photos/cold.gga"), "{notice}");
        assert!(notice.contains("Glacier Deep Archive"), "{notice}");
        assert!(notice.contains("Opened the .ggi index"), "{notice}");
        assert!(notice.contains("s3://photos/cold.ggi"), "{notice}");
    });
    let state = server.state.lock().unwrap();
    assert!(state.objects.contains_key("cold.gga"));
    assert!(state.objects.contains_key("cold.ggi"));
    assert!(
        state.objects["cold.gga"]
            .headers
            .contains("x-amz-storage-class: DEEP_ARCHIVE")
    );
    assert!(
        state.objects["cold.ggi"]
            .headers
            .contains("x-amz-storage-class: STANDARD")
    );
    assert!(
        !state.events.iter().any(|event| event == "GET cold.gga"),
        "{:?}",
        state.events
    );
}

#[gpui_kit::test]
fn resumable_s3_creation_completes_through_upload_jobs(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("resumable");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("note.txt"), "resumable").unwrap();
    let jobs_dir = root.path().join("jobs");
    let server = crate::test_support::upload_fixture::Server::start();
    let client = crate::test_support::upload_client(&server);
    let ui = Fixture::new_sized(cx, 1000., 900.);
    let target_jobs = jobs_dir.clone();
    ui.update(cx, |_, cx| {
        ui.view.update(cx, |view, _| {
            view.jobs_dir = Some(target_jobs);
            install_s3_client(view, client);
        });
    });
    open_new_archive_for(&ui, cx, &source);
    configure_s3_creation(&ui, cx, "s3://photos/resumable.gga", None, None);
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        w.click("resumable", cx);
        w.click("storage-standard", cx);
        w.render_frame(cx);
        w.click("create-destination", cx);
    });
    cx.run_until_parked();
    assert!(server.state.lock().unwrap().events.is_empty());
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        assert!(
            ui.view
                .read(cx)
                .create_options
                .as_ref()
                .unwrap()
                .s3_estimate
                .is_some()
        );
        w.click("create-destination", cx);
    });
    cx.run_until_parked();
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let view = ui.view.read(cx);
        assert!(view.busy.is_none());
        let browser = view.browser.as_ref().unwrap();
        assert_eq!(browser.name, "s3://photos/resumable.gga");
        assert_eq!(browser.report.pairing, Pairing::Embedded);
        assert!(view.notice.as_ref().unwrap().contains("Created"));
    });
    let jobs = UploadJobs::new(&jobs_dir).unwrap().list().unwrap();
    assert_eq!(jobs.len(), 1);
    assert!(jobs[0].direct_pack);
    assert_eq!(jobs[0].phase, JobPhase::Completed);
    let state = server.state.lock().unwrap();
    assert!(state.objects.contains_key("resumable.gga"));
    assert!(state.objects.contains_key("resumable.ggi"));
}

#[gpui_kit::test]
fn pausing_an_in_flight_s3_creation_routes_to_upload_jobs(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let server = crate::test_support::upload_fixture::Server::start();
    let (store, id, _) = seed_upload_job(root.path(), &server, None);
    let ui = Fixture::new(cx);
    let jobs_dir = root.path().join("jobs");
    ui.update(cx, |_, cx| {
        ui.view.update(cx, |view, _| {
            view.jobs_dir = Some(jobs_dir);
            view.busy = Some(Busy::Running {
                label: "Creating archive…",
                token: gaga_app::CancellationToken::default(),
                progress: gaga_app::Progress::default(),
                show_bytes: true,
                job_id: Some(id.clone()),
                pause_requested: false,
            });
        });
    });
    ui.update(cx, |_, cx| {
        ui.view.update(cx, |view, cx| view.pause_or_cancel(cx));
    });
    cx.run_until_parked();
    assert!(store.status(&id).unwrap().pause_requested);
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        let Some(Busy::Running {
            job_id,
            pause_requested,
            ..
        }) = &view.busy
        else {
            panic!("pause keeps the running creation visible");
        };
        assert_eq!(job_id.as_deref(), Some(id.as_str()));
        assert!(*pause_requested);
    });
}

#[gpui_kit::test]
fn delayed_pause_error_only_updates_the_requesting_job(cx: &mut TestAppContext) {
    let ui = Fixture::new(cx);
    let running = |id: &str, pause_requested| Busy::Running {
        label: "Creating archive…",
        token: gaga_app::CancellationToken::default(),
        progress: gaga_app::Progress::default(),
        show_bytes: true,
        job_id: Some(id.to_owned()),
        pause_requested,
    };
    for active in [None, Some("next"), Some("original")] {
        ui.update(cx, |_, cx| {
            ui.view.update(cx, |view, cx| {
                // No store forces a pause error. Change the view before its callback runs.
                view.jobs_dir = None;
                view.busy = Some(running("original", false));
                view.pause_or_cancel(cx);
                if active != Some("original") {
                    view.busy = active.map(|id| running(id, true));
                }
                view.notice = Some("Archive created.".into());
            });
        });
        ui.update(cx, |_, cx| {
            let view = ui.view.read(cx);
            if active == Some("original") {
                assert!(view.notice.as_ref().unwrap().contains("GAGA_JOBS_DIR"));
            } else {
                assert_eq!(view.notice.as_deref(), Some("Archive created."));
            }
            if let Some(Busy::Running {
                pause_requested, ..
            }) = &view.busy
            {
                assert_eq!(*pause_requested, active == Some("next"));
            }
        });
    }
}

#[gpui_kit::test]
fn s3_creation_validates_destination_and_client_errors(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("invalid");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("note.txt"), "invalid").unwrap();
    let server = crate::test_support::upload_fixture::Server::start();
    let client = crate::test_support::upload_client(&server);
    let ui = Fixture::new(cx);
    ui.update(cx, |_, cx| {
        ui.view
            .update(cx, |view, _| install_s3_client(view, client));
    });
    open_new_archive_for(&ui, cx, &source);
    configure_s3_creation(&ui, cx, "s3://photos/invalid.ggi", None, None);
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        w.click("create-destination", cx);
    });
    cx.run_until_parked();
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let view = ui.view.read(cx);
        assert!(view.busy.is_none());
        let options = view.create_options.as_ref().unwrap();
        assert!(options.error.as_ref().unwrap().contains("must end in .gga"));
        assert!(options.s3_estimate.is_none());
        let uri = view.create_s3_uri.clone();
        uri.update(cx, |input, cx| {
            input.set_value("s3://photos/invalid.gga", w, cx);
        });
        ui.view.update(cx, |view, _| {
            view.s3_client_factory = Some(Arc::new(move |_| {
                Err(
                    gaga_app::Error::new(gaga_app::ErrorKind::Unavailable, "AWS request failed")
                        .with_source(gaga_app::s3::AwsError::MissingRegion),
                )
            }));
        });
        w.render_frame(cx);
        w.click("create-destination", cx);
    });
    cx.run_until_parked();
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let view = ui.view.read(cx);
        assert!(view.busy.is_none());
        let options = view.create_options.as_ref().unwrap();
        assert!(options.s3_estimate.is_none());
        assert!(
            options
                .error
                .as_ref()
                .unwrap()
                .contains("AWS region missing")
        );
    });
    assert!(server.state.lock().unwrap().events.is_empty());
}

#[gpui_kit::test]
fn resumable_s3_estimate_rejects_job_store_inside_source(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().to_path_buf();
    let jobs_dir = source.join("jobs");
    let server = crate::test_support::upload_fixture::Server::start();
    let client = crate::test_support::upload_client(&server);
    let ui = Fixture::new_sized(cx, 1000., 900.);
    let target_jobs = jobs_dir.clone();
    ui.update(cx, |_, cx| {
        ui.view.update(cx, |view, _| {
            view.jobs_dir = Some(target_jobs);
            install_s3_client(view, client);
        });
    });
    open_new_archive_for(&ui, cx, &source);
    configure_s3_creation(&ui, cx, "s3://photos/nested.gga", None, None);
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        w.click("resumable", cx);
        w.render_frame(cx);
        w.click("create-destination", cx);
    });
    cx.run_until_parked();
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let view = ui.view.read(cx);
        assert!(view.busy.is_none());
        let options = view.create_options.as_ref().unwrap();
        assert!(options.s3_estimate.is_none());
        assert!(
            options
                .error
                .as_ref()
                .unwrap()
                .contains("outside the source tree")
        );
    });
    assert!(!jobs_dir.exists());
    assert!(server.state.lock().unwrap().events.is_empty());
}

#[gpui_kit::test]
fn cancelling_s3_estimate_returns_to_the_creation_panel(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("cancel-estimate");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("note.txt"), "cancelled").unwrap();
    let server = crate::test_support::upload_fixture::Server::start();
    let client = crate::test_support::upload_client(&server);
    let ui = Fixture::new_sized(cx, 1000., 900.);
    ui.update(cx, |_, cx| {
        ui.view
            .update(cx, |view, _| install_s3_client(view, client));
    });
    open_new_archive_for(&ui, cx, &source);
    configure_s3_creation(&ui, cx, "s3://photos/cancelled.gga", None, None);
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        w.click("create-destination", cx);
        assert!(matches!(
            ui.view.read(cx).busy,
            Some(Busy::Estimating { .. })
        ));
        w.press("escape", cx);
        w.render_frame(cx);
        assert_eq!(w.find_all_by_label("Cancelling…").len(), 1);
        assert_eq!(w.find_all_by_label("Estimating…").len(), 1);
    });
    cx.run_until_parked();
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let view = ui.view.read(cx);
        assert!(view.busy.is_none());
        let options = view.create_options.as_ref().unwrap();
        assert!(options.s3_estimate.is_none());
        assert!(options.error.is_some());
        assert!(view.create_s3_uri.read(cx).focus_handle(cx).is_focused(w));
    });
    assert!(server.state.lock().unwrap().events.is_empty());
}

#[gpui_kit::test]
fn s3_creation_input_ime_composition_does_not_submit(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("ime");
    fs::create_dir(&source).unwrap();
    let ui = Fixture::new(cx);
    open_new_archive_for(&ui, cx, &source);
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        w.click("destination-s3", cx);
        w.render_frame(cx);
        let input = ui.view.read(cx).create_s3_uri.clone();
        let mut handler = ElementInputHandler::new(w.find("create-s3-uri").bounds(), input);
        handler.replace_and_mark_text_in_range(None, "東", Some(1..1), w, cx);
    });
    ui.update(cx, |w, cx| {
        assert!(ui.view.read(cx).create_s3_uri.read(cx).is_composing());
        w.press("enter", cx);
        let view = ui.view.read(cx);
        assert!(view.busy.is_none());
        let options = view.create_options.as_ref().unwrap();
        assert!(options.error.is_none());
        assert!(options.s3_estimate.is_none());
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
        "Archive creation",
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

fn install_s3_client(view: &mut Desktop, client: gaga_app::s3::S3Client) {
    view.s3_client_factory = Some(Arc::new(move |_| Ok(client.clone())));
}

fn install_s3_client_recording(
    view: &mut Desktop,
    client: gaga_app::s3::S3Client,
) -> Arc<Mutex<Vec<AwsOptions>>> {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = seen.clone();
    view.s3_client_factory = Some(Arc::new(move |aws| {
        record.lock().unwrap().push(aws);
        Ok(client.clone())
    }));
    seen
}

fn open_new_archive_for(ui: &Fixture, cx: &mut TestAppContext, source: &Path) {
    ui.update(cx, |w, cx| w.press("cmd-n", cx));
    let source = source.to_path_buf();
    cx.simulate_path_prompt_response(move |options| {
        assert!(options.files && options.directories && !options.multiple);
        Some(vec![source.clone()])
    });
    cx.run_until_parked();
}

fn configure_s3_creation(
    ui: &Fixture,
    cx: &mut TestAppContext,
    uri: &str,
    profile: Option<&str>,
    region: Option<&str>,
) {
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        w.click("destination-s3", cx);
        w.render_frame(cx);
        w.input(uri, cx);
        let profile_input = ui.view.read(cx).create_s3_profile.clone();
        let region_input = ui.view.read(cx).create_s3_region.clone();
        profile_input.update(cx, |input, cx| {
            input.set_value(profile.unwrap_or(""), w, cx);
        });
        region_input.update(cx, |input, cx| {
            input.set_value(region.unwrap_or(""), w, cx);
        });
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

fn seed_upload_job(
    root: &Path,
    server: &crate::test_support::upload_fixture::Server,
    profile: Option<&str>,
) -> (UploadJobs, String, PathBuf) {
    let jobs_dir = root.join("jobs");
    let archive = root.join("upload-source.gga");
    fs::copy(vector("single.gga"), &archive).unwrap();
    let store = UploadJobs::new(&jobs_dir).unwrap();
    let client = crate::test_support::upload_client(server);
    let mut ignore = |_| {};
    let ctx = &mut OperationContext::new(&mut ignore);
    let id = store
        .create_upload(
            &client,
            &archive,
            "s3://photos/job.gga".parse().unwrap(),
            UploadJobOptions {
                part_bytes: Some(5 << 20),
                aws: AwsOptions {
                    profile: profile.map(str::to_owned),
                    region: None,
                },
                ..Default::default()
            },
            ctx,
        )
        .unwrap();
    (store, id, archive)
}

fn seed_direct_pack_job(
    root: &Path,
    server: &crate::test_support::upload_fixture::Server,
) -> (UploadJobs, String) {
    let jobs_dir = root.join("jobs");
    let source = root.join("pack-source");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("note.txt"), "direct").unwrap();
    let store = UploadJobs::new(&jobs_dir).unwrap();
    let client = crate::test_support::upload_client(server);
    let options = PackOptions::s3(&source, "s3://photos/direct.gga".parse().unwrap());
    let mut ignore = |_| {};
    let ctx = &mut OperationContext::new(&mut ignore);
    let id = store
        .create_pack(
            &client,
            &options,
            TransferOptions {
                part_bytes: Some(5 << 20),
                ..Default::default()
            },
            AwsOptions {
                profile: Some("direct".into()),
                region: None,
            },
            ctx,
        )
        .unwrap();
    (store, id)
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
fn jobs_panel_lists_local_and_s3_jobs_with_kinds_and_bytes(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let server = crate::test_support::upload_fixture::Server::start();
    let (_, pack_id, _) = seed_pack_job(root.path());
    let (upload_store, upload_id, archive) = seed_upload_job(root.path(), &server, Some("backup"));
    let (direct_store, direct_id) = seed_direct_pack_job(root.path(), &server);
    let ui = Fixture::new(cx);
    open_jobs_panel(&ui, cx, &root.path().join("jobs"));
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        let panel = view.jobs.as_ref().unwrap();
        assert!(panel.load_error.is_none());
        assert!(panel.action_error.is_none());
        assert_eq!(panel.jobs.len(), 1);
        assert_eq!(panel.jobs[0].id, pack_id);
        assert_eq!(panel.s3_jobs.len(), 2);
        let upload = panel
            .s3_jobs
            .iter()
            .find(|job| job.id == upload_id)
            .unwrap();
        assert!(!upload.direct_pack);
        assert_eq!(upload.phase, JobPhase::Writing);
        assert_eq!(upload.confirmed_bytes, 0);
        assert_eq!(upload.archive_bytes, fs::metadata(&archive).unwrap().len());
        assert!(!upload.archive_bytes_estimated);
        assert_eq!(upload.aws.profile.as_deref(), Some("backup"));
        assert_eq!(upload.aws.region.as_deref(), Some("us-west-2"));
        let direct = panel
            .s3_jobs
            .iter()
            .find(|job| job.id == direct_id)
            .unwrap();
        assert!(direct.direct_pack);
        assert!(direct.archive_bytes_estimated);
        assert_eq!(direct.aws.profile.as_deref(), Some("direct"));
        assert_eq!(direct.aws.region.as_deref(), Some("us-west-2"));
    });
    assert!(!upload_store.status(&upload_id).unwrap().direct_pack);
    assert!(direct_store.status(&direct_id).unwrap().direct_pack);
}

#[test]
fn s3_job_rows_distinguish_estimated_bytes_and_controls() {
    use super::view::{s3_job_controls, s3_job_kind, s3_job_progress, s3_job_status};
    let upload = UploadJobStatus {
        id: "upload1".into(),
        phase: JobPhase::Writing,
        running: false,
        pause_requested: true,
        confirmed_bytes: 1024,
        archive_bytes: 2048,
        direct_pack: false,
        archive_bytes_estimated: false,
        aws: AwsOptions {
            profile: Some("backup".into()),
            region: Some("eu-west-1".into()),
        },
    };
    assert_eq!(s3_job_kind(&upload), "upload");
    let progress = s3_job_progress(&upload);
    assert!(progress.contains("1.0 KiB confirmed"), "{progress}");
    assert!(progress.contains("archive 2.0 KiB"), "{progress}");
    assert!(!progress.contains("estimated"), "{progress}");
    assert_eq!(s3_job_status(&upload, false), "paused");
    let (pause, resume, cancel) = s3_job_controls(&upload, false, false);
    assert!(!pause && resume && cancel);
    assert_eq!(s3_job_status(&upload, true), "starting");

    let mut direct = upload.clone();
    direct.id = "direct1".into();
    direct.direct_pack = true;
    direct.archive_bytes_estimated = true;
    direct.pause_requested = false;
    direct.running = true;
    assert_eq!(s3_job_kind(&direct), "s3-pack");
    let progress = s3_job_progress(&direct);
    assert!(progress.contains("1.0 KiB confirmed"), "{progress}");
    assert!(
        progress.contains("estimated archive ≤ 2.0 KiB"),
        "{progress}"
    );
    assert_eq!(s3_job_status(&direct, false), "running");
    let (pause, resume, cancel) = s3_job_controls(&direct, false, false);
    assert!(pause && !resume && !cancel);
    let (pause, resume, cancel) = s3_job_controls(&direct, true, false);
    assert!(pause && !resume && !cancel);
    let (pause, resume, cancel) = s3_job_controls(&direct, false, true);
    assert!(!pause && !resume && !cancel);
    for phase in [
        JobPhase::Staging,
        JobPhase::Completing,
        JobPhase::Publishing,
    ] {
        let mut job = direct.clone();
        job.phase = phase;
        assert!(s3_job_controls(&job, true, false).0, "{phase:?}");
    }
    for phase in [JobPhase::Cleanup, JobPhase::Cancelling] {
        let mut job = direct.clone();
        job.phase = phase;
        assert!(!s3_job_controls(&job, true, false).0, "{phase:?}");
    }
    direct.pause_requested = true;
    assert!(!s3_job_controls(&direct, false, false).0);
    direct.running = false;
    assert_eq!(s3_job_status(&direct, false), "paused");
    assert!(!s3_job_controls(&direct, true, false).1);
    assert!(!s3_job_controls(&direct, true, false).2);
    assert!(!s3_job_controls(&direct, false, true).1);
    assert!(!s3_job_controls(&direct, false, true).2);

    for (phase, expected) in [
        (JobPhase::Staging, (false, true, true)),
        (JobPhase::Completing, (false, true, false)),
        (JobPhase::Publishing, (false, true, false)),
        (JobPhase::Cleanup, (false, true, false)),
        (JobPhase::Cancelling, (false, false, true)),
        (JobPhase::Completed, (false, false, false)),
        (JobPhase::Cancelled, (false, false, false)),
    ] {
        let mut job = upload.clone();
        job.phase = phase;
        job.pause_requested = false;
        let (pause, resume, cancel) = s3_job_controls(&job, false, false);
        assert_eq!((pause, resume, cancel), expected, "{phase:?}");
    }
}

#[gpui_kit::test]
fn jobs_panel_pauses_and_resumes_an_s3_upload_job(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let server = crate::test_support::upload_fixture::Server::start();
    let (store, id, _) = seed_upload_job(root.path(), &server, Some("backup"));
    let lock_path = root
        .path()
        .join("jobs")
        .join(format!(".gaga-upload-{id}"))
        .join("worker.lock");
    let worker = fs::File::options()
        .read(true)
        .write(true)
        .open(lock_path)
        .unwrap();
    worker.try_lock().unwrap();
    let ui = Fixture::new(cx);
    let client = crate::test_support::upload_client(&server);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = seen.clone();
    ui.update(cx, |_, cx| {
        ui.view.update(cx, |view, _| {
            let factory_client = client.clone();
            view.s3_client_factory = Some(Arc::new(move |aws| {
                record.lock().unwrap().push(aws);
                Ok(factory_client.clone())
            }));
        });
    });
    open_jobs_panel(&ui, cx, &root.path().join("jobs"));
    ui.update(cx, |w, cx| {
        assert!(ui.view.read(cx).jobs.as_ref().unwrap().s3_jobs[0].running);
        w.click(format!("job-pause-{id}"), cx);
    });
    cx.run_until_parked();
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        let panel = view.jobs.as_ref().unwrap();
        assert!(panel.pending.is_none());
        assert!(panel.s3_jobs[0].running);
        assert!(panel.s3_jobs[0].pause_requested);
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
            assert!(!panel.s3_jobs[0].running);
            assert!(panel.s3_jobs[0].pause_requested);
        }
        w.click(format!("job-resume-{id}"), cx);
    });
    cx.run_until_parked();
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        let panel = view.jobs.as_ref().unwrap();
        assert!(view.resuming_jobs.is_empty());
        assert_eq!(panel.s3_jobs[0].phase, JobPhase::Completed);
        assert!(panel.load_error.is_none());
        assert!(panel.action_error.is_none());
    });
    assert_eq!(store.status(&id).unwrap().phase, JobPhase::Completed);
    assert!(server.state.lock().unwrap().objects.contains_key("job.gga"));
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].profile.as_deref(), Some("backup"));
    assert_eq!(seen[0].region.as_deref(), Some("us-west-2"));
}

#[gpui_kit::test]
fn jobs_panel_cancels_an_idle_s3_upload_job(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let server = crate::test_support::upload_fixture::Server::start();
    let (store, id, _) = seed_upload_job(root.path(), &server, Some("backup"));
    server.state.lock().unwrap().lose_part = Some(1);
    assert!(
        store
            .resume(
                &id,
                &crate::test_support::upload_client(&server),
                &mut OperationContext::new(&mut |_| {}),
            )
            .is_err()
    );
    assert!(
        server
            .state
            .lock()
            .unwrap()
            .events
            .iter()
            .any(|event| event == "POST job.gga")
    );
    let ui = Fixture::new(cx);
    let client = crate::test_support::upload_client(&server);
    let mut seen = None;
    ui.update(cx, |_, cx| {
        ui.view.update(cx, |view, _| {
            seen = Some(install_s3_client_recording(view, client));
        });
    });
    open_jobs_panel(&ui, cx, &root.path().join("jobs"));
    ui.update(cx, |w, cx| w.click(format!("job-cancel-{id}"), cx));
    cx.run_until_parked();
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        let panel = view.jobs.as_ref().unwrap();
        assert!(panel.pending.is_none());
        assert_eq!(panel.s3_jobs[0].phase, JobPhase::Cancelled);
        assert!(panel.load_error.is_none());
        assert!(panel.action_error.is_none());
    });
    assert_eq!(store.status(&id).unwrap().phase, JobPhase::Cancelled);
    let seen = seen.unwrap().lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].profile.as_deref(), Some("backup"));
    assert_eq!(seen[0].region.as_deref(), Some("us-west-2"));
    assert!(
        server
            .state
            .lock()
            .unwrap()
            .events
            .iter()
            .any(|event| event == "DELETE job.gga")
    );
}

#[gpui_kit::test]
fn jobs_panel_reports_busy_and_missing_s3_upload_state(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let server = crate::test_support::upload_fixture::Server::start();
    let (store, id, _) = seed_upload_job(root.path(), &server, None);
    let ui = Fixture::new(cx);
    let client = crate::test_support::upload_client(&server);
    ui.update(cx, |_, cx| {
        ui.view
            .update(cx, |view, _| install_s3_client(view, client));
    });
    open_jobs_panel(&ui, cx, &root.path().join("jobs"));
    let lock_path = root
        .path()
        .join("jobs")
        .join(format!(".gaga-upload-{id}"))
        .join("worker.lock");
    let worker = fs::File::options()
        .read(true)
        .write(true)
        .open(&lock_path)
        .unwrap();
    worker.try_lock().unwrap();
    ui.update(cx, |w, cx| w.click(format!("job-resume-{id}"), cx));
    cx.run_until_parked();
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        let panel = view.jobs.as_ref().unwrap();
        assert!(view.resuming_jobs.is_empty());
        assert!(
            panel
                .action_error
                .as_ref()
                .unwrap()
                .contains("Another worker")
        );
        assert_eq!(store.status(&id).unwrap().phase, JobPhase::Writing);
    });
    drop(worker);
    ui.update(cx, |w, cx| w.click("jobs-refresh", cx));
    cx.run_until_parked();

    server.state.lock().unwrap().lose_part = Some(1);
    ui.update(cx, |w, cx| w.click(format!("job-resume-{id}"), cx));
    cx.run_until_parked();
    assert_eq!(store.status(&id).unwrap().phase, JobPhase::Writing);
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        let panel = view.jobs.as_ref().unwrap();
        assert!(view.resuming_jobs.is_empty());
        assert!(panel.action_error.is_some());
    });
    server.state.lock().unwrap().expired = true;
    ui.update(cx, |w, cx| {
        assert!(
            w.try_find(format!("job-resume-{id}")).is_some(),
            "resume remains available after a retryable failure"
        );
        w.click(format!("job-resume-{id}"), cx);
    });
    cx.run_until_parked();
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        let panel = view.jobs.as_ref().unwrap();
        assert!(view.resuming_jobs.is_empty());
        assert_job_error_has_no_credentials(panel.action_error.as_deref().unwrap());
        assert!(
            panel
                .action_error
                .as_ref()
                .unwrap()
                .contains("upload no longer exists"),
            "{:?}",
            panel.action_error
        );
    });
}

fn assert_job_error_has_no_credentials(message: &str) {
    assert!(!message.contains("fixtureOnlySecret"));
    assert!(!message.contains("TESTKEY"));
}

#[gpui_kit::test]
fn jobs_panel_resumes_an_s3_pack_job(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let server = crate::test_support::upload_fixture::Server::start();
    let (store, id) = seed_direct_pack_job(root.path(), &server);
    let ui = Fixture::new(cx);
    let client = crate::test_support::upload_client(&server);
    ui.update(cx, |_, cx| {
        ui.view
            .update(cx, |view, _| install_s3_client(view, client));
    });
    open_jobs_panel(&ui, cx, &root.path().join("jobs"));
    ui.update(cx, |w, cx| {
        let view = ui.view.read(cx);
        let job = &view.jobs.as_ref().unwrap().s3_jobs[0];
        assert_eq!(job.id, id);
        assert!(job.direct_pack);
        assert!(job.archive_bytes_estimated);
        w.click(format!("job-resume-{id}"), cx);
    });
    cx.run_until_parked();
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        let panel = view.jobs.as_ref().unwrap();
        assert!(view.resuming_jobs.is_empty());
        assert_eq!(panel.s3_jobs[0].phase, JobPhase::Completed);
        assert!(panel.action_error.is_none());
    });
    assert_eq!(store.status(&id).unwrap().phase, JobPhase::Completed);
    let state = server.state.lock().unwrap();
    assert!(state.objects.contains_key("direct.gga"));
    assert!(state.objects.contains_key("direct.ggi"));
}

#[gpui_kit::test]
fn jobs_panel_reports_s3_client_setup_errors(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let server = crate::test_support::upload_fixture::Server::start();
    let (store, id, _) = seed_upload_job(root.path(), &server, Some("backup"));
    let ui = Fixture::new(cx);
    ui.update(cx, |_, cx| {
        ui.view.update(cx, |view, _| {
            view.s3_client_factory = Some(Arc::new(move |_| {
                Err(
                    gaga_app::Error::new(gaga_app::ErrorKind::Unavailable, "AWS request failed")
                        .with_source(gaga_app::s3::AwsError::MissingRegion),
                )
            }));
        });
    });
    open_jobs_panel(&ui, cx, &root.path().join("jobs"));
    ui.update(cx, |w, cx| w.click(format!("job-resume-{id}"), cx));
    cx.run_until_parked();
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        let panel = view.jobs.as_ref().unwrap();
        assert!(view.resuming_jobs.is_empty());
        assert!(
            panel
                .action_error
                .as_ref()
                .unwrap()
                .contains("AWS region missing"),
            "{:?}",
            panel.action_error
        );
    });
    assert_eq!(store.status(&id).unwrap().phase, JobPhase::Writing);
}

#[gpui_kit::test]
fn jobs_panel_refuses_to_close_or_cancel_while_resuming(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let server = crate::test_support::upload_fixture::Server::start();
    let (store, id, _) = seed_upload_job(root.path(), &server, None);
    let ui = Fixture::new(cx);
    open_jobs_panel(&ui, cx, &root.path().join("jobs"));
    ui.update(cx, |w, cx| {
        ui.view.update(cx, |view, _| {
            view.jobs.as_mut().unwrap().pending = Some(id.clone());
        });
        w.press("escape", cx);
        w.click("jobs-close", cx);
    });
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        let panel = view.jobs.as_ref().unwrap();
        assert_eq!(panel.pending.as_deref(), Some(id.as_str()));
        assert!(view.resuming_jobs.is_empty());
    });
    ui.update(cx, |w, cx| {
        ui.view.update(cx, |view, _| {
            view.jobs.as_mut().unwrap().pending = None;
            view.resuming_jobs
                .insert(id.clone(), gaga_app::CancellationToken::default());
        });
        ui.view.update(cx, |view, cx| {
            view.job_action(id.clone(), super::JobAction::Cancel, cx)
        });
        let view = ui.view.read(cx);
        assert!(view.jobs.as_ref().unwrap().pending.is_none());
        assert_eq!(store.status(&id).unwrap().phase, JobPhase::Writing);
        w.press("escape", cx);
    });
    ui.update(cx, |_, cx| assert!(ui.view.read(cx).jobs.is_none()));
}

#[gpui_kit::test]
fn jobs_panel_allows_pause_while_resuming_a_job(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let server = crate::test_support::upload_fixture::Server::start();
    let (store, id, _) = seed_upload_job(root.path(), &server, None);
    let ui = Fixture::new(cx);
    open_jobs_panel(&ui, cx, &root.path().join("jobs"));
    ui.update(cx, |_, cx| {
        ui.view.update(cx, |view, _| {
            view.resuming_jobs
                .insert(id.clone(), gaga_app::CancellationToken::default());
        });
    });
    ui.update(cx, |_, cx| {
        ui.view.update(cx, |view, cx| {
            view.job_action(id.clone(), super::JobAction::Pause, cx)
        });
    });
    cx.run_until_parked();
    assert!(store.status(&id).unwrap().pause_requested);
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        assert!(view.jobs.as_ref().unwrap().pending.is_none());
        assert!(view.jobs.as_ref().unwrap().action_error.is_none());
    });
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

/// Opens an archive of the files `a` to `d`, whose row IDs are 0 to 3.
fn open_four_files(cx: &mut TestAppContext) -> (Fixture, tempfile::TempDir) {
    let root = tempfile::tempdir().unwrap();
    let input = root.path().join("input");
    fs::create_dir(&input).unwrap();
    for name in ["a", "b", "c", "d"] {
        fs::write(input.join(name), name).unwrap();
    }
    let archive = root.path().join("checks.gga");
    gaga_app::pack(
        &PackOptions::new(&input, &archive),
        &mut OperationContext::new(&mut |_| {}),
    )
    .unwrap();
    let ui = Fixture::new(cx);
    ui.drop_file(cx, archive);
    (ui, root)
}

#[track_caller]
fn assert_checked(ui: &Fixture, expected: &[usize], cx: &App) {
    let mut checked: Vec<_> = ui.view.read(cx).checked.iter().copied().collect();
    checked.sort_unstable();
    assert_eq!(checked, expected);
}

#[gpui_kit::test]
fn clicking_a_checkbox_toggles_only_that_entry(cx: &mut TestAppContext) {
    use gpui_kit::Modifiers;
    let (ui, _root) = open_four_files(cx);
    let secondary = Modifiers {
        platform: cfg!(target_os = "macos"),
        control: !cfg!(target_os = "macos"),
        ..Default::default()
    };
    let shift = Modifiers {
        shift: true,
        ..Default::default()
    };
    let alt = Modifiers {
        alt: true,
        ..Default::default()
    };
    ui.update(cx, |w, cx| {
        // The cursor starts on the first row, which must stay unchecked.
        w.click(("entry-check", 2_usize), cx);
        assert_checked(&ui, &[2], cx);
        assert_eq!(ui.view.read(cx).selected, 2);
        w.click(("entry-check", 3_usize), cx);
        assert_checked(&ui, &[2, 3], cx);
        w.click(("entry-check", 2_usize), cx);
        assert_checked(&ui, &[3], cx);
        w.press("space", cx);
        assert_checked(&ui, &[2, 3], cx);
        w.click_with_modifiers(("entry-check", 0_usize), shift, cx);
        assert_checked(&ui, &[0, 1, 2, 3], cx);
        assert_eq!(ui.view.read(cx).selected, 0);
        w.click_with_modifiers(("entry-check", 1_usize), secondary, cx);
        assert_checked(&ui, &[0, 2, 3], cx);
        w.click_with_modifiers(("entry-check", 1_usize), alt, cx);
        assert_checked(&ui, &[0, 2, 3], cx);
        w.click(("entry", 1_usize), cx);
        assert_checked(&ui, &[], cx);
        assert_eq!(ui.view.read(cx).selected, 1);
        w.click_with_modifiers(("entry-check", 3_usize), secondary, cx);
        assert_checked(&ui, &[3], cx);
    });
}

#[gpui_kit::test]
fn a_checkbox_covers_the_leading_edge_of_its_row(cx: &mut TestAppContext) {
    let (ui, _root) = open_four_files(cx);
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let row = w.find(("entry", 1_usize)).bounds();
        let check = w.find(("entry-check", 1_usize)).bounds();
        assert_eq!(check.origin, row.origin);
        assert_eq!(check.size, size(px(32.), row.size.height));
        w.click(("entry-check", 0_usize), cx);
        w.click_at(("entry", 1_usize), point(px(1.), px(1.)), cx);
        assert_checked(&ui, &[0, 1], cx);
        w.click_at(("entry", 1_usize), point(px(31.), px(27.)), cx);
        assert_checked(&ui, &[0], cx);
        w.click_at(("entry", 1_usize), point(px(33.), px(14.)), cx);
        assert_checked(&ui, &[], cx);
    });
}

#[gpui_kit::test]
fn a_checkbox_press_released_elsewhere_keeps_the_checks(cx: &mut TestAppContext) {
    let (ui, _root) = open_four_files(cx);
    ui.update(cx, |w, cx| {
        w.click(("entry-check", 0_usize), cx);
        w.click(("entry-check", 2_usize), cx);
        let check = w.find(("entry-check", 1_usize)).bounds().center();
        for target in [
            w.find(("entry", 1_usize)).bounds().center(),
            w.find(("entry", 3_usize)).bounds().center(),
        ] {
            w.drag(check, target, cx);
            assert_checked(&ui, &[0, 2], cx);
            assert_eq!(ui.view.read(cx).selected, 2);
        }
    });
}

#[gpui_kit::test]
fn checkboxes_follow_the_filter_and_the_lock(cx: &mut TestAppContext) {
    let (ui, _root) = open_four_files(cx);
    ui.update(cx, |w, cx| w.input("c", cx));
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        assert_eq!(ui.view.read(cx).page.rows.len(), 1);
        // The row ID differs from its position on the page.
        w.click(("entry-check", 2_usize), cx);
        assert_checked(&ui, &[2], cx);
        assert_eq!(ui.view.read(cx).selected, 0);
        ui.view
            .update(cx, |view, _| view.busy = Some(Busy::Choosing));
        w.click(("entry-check", 2_usize), cx);
        assert_checked(&ui, &[2], cx);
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
fn s3_action_opens_panel_and_locks_the_window(cx: &mut TestAppContext) {
    use super::menu::OpenS3;
    let ui = Fixture::new(cx);
    ui.open(cx, "unicode.gga");
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        assert!(w.is_action_available(&OpenS3, cx));
        w.click("open-s3", cx);
    });
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let view = ui.view.read(cx);
        assert!(view.s3_open.is_some());
        assert!(!view.filter.read(cx).is_editable());
        assert!(view.s3_uri.read(cx).focus_handle(cx).is_focused(w));
        assert!(!w.is_action_available(&OpenS3, cx));
        w.press("escape", cx);
    });
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let view = ui.view.read(cx);
        assert!(view.s3_open.is_none());
        assert_eq!(view.browser.as_ref().unwrap().name, "unicode.gga");
        assert!(view.filter.read(cx).is_editable());
        assert!(view.filter.read(cx).focus_handle(cx).is_focused(w));
    });
}

#[gpui_kit::test]
fn s3_panel_opens_an_archive_and_keeps_detached_index_browse_only(cx: &mut TestAppContext) {
    let origin = crate::test_support::fixture::Server::start();
    let client = crate::test_support::client(&origin);
    let ui = Fixture::new(cx);
    let mut seen = None;
    ui.update(cx, |_, cx| {
        ui.view.update(cx, |view, _| {
            seen = Some(install_s3_client_recording(view, client));
        });
    });
    ui.update(cx, |w, cx| {
        w.press("cmd-shift-o", cx);
    });
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        assert!(ui.view.read(cx).s3_open.is_some());
        w.input("s3://photos/online.gga", cx);
        let profile = ui.view.read(cx).s3_profile.clone();
        let region = ui.view.read(cx).s3_region.clone();
        profile.update(cx, |input, cx| input.set_value("backup", w, cx));
        region.update(cx, |input, cx| input.set_value("eu-north-1", w, cx));
        w.press("enter", cx);
    });
    cx.run_until_parked();
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let view = ui.view.read(cx);
        assert!(view.busy.is_none());
        assert!(view.s3_open.is_none());
        let browser = view.browser.as_ref().unwrap();
        assert_eq!(browser.name, "s3://photos/online.gga");
        assert_eq!(browser.report.pairing, Pairing::Embedded);
        assert_eq!(view.page.rows[0].path, "a");
        assert!(view.filter.read(cx).focus_handle(cx).is_focused(w));
        assert!(view.filter.read(cx).value().is_empty());
        w.click("extract", cx);
    });
    let seen = seen.unwrap().lock().unwrap().clone();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].profile.as_deref(), Some("backup"));
    assert_eq!(seen[0].region.as_deref(), Some("eu-north-1"));
    let out = tempfile::tempdir().unwrap();
    let target = out.path().to_path_buf();
    cx.simulate_path_prompt_response(move |options| {
        assert!(options.directories && !options.files);
        Some(vec![target])
    });
    cx.run_until_parked();
    assert_eq!(fs::read(out.path().join("a")).unwrap(), b"abc");
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        assert!(
            ui.view
                .read(cx)
                .notice
                .as_ref()
                .unwrap()
                .contains("File extracted")
        );
        w.press("cmd-shift-o", cx);
    });
    ui.update(cx, |w, cx| {
        w.input("s3://photos/album.ggi", cx);
        w.press("enter", cx);
    });
    cx.run_until_parked();
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let view = ui.view.read(cx);
        assert!(view.busy.is_none());
        let browser = view.browser.as_ref().unwrap();
        assert_eq!(browser.name, "s3://photos/album.ggi");
        assert_eq!(browser.report.pairing, Pairing::Unchecked);
        assert_eq!(view.page.rows[0].path, "a");
        assert!(!view.can_extract());
        w.press("enter", cx);
    });
    assert!(!cx.did_prompt_for_paths());
    assert!(origin.trace().iter().all(|request| request.method == "GET"));
}

#[gpui_kit::test]
fn cancelling_an_in_flight_s3_open_keeps_the_panel_and_refocuses_it(cx: &mut TestAppContext) {
    let origin = crate::test_support::fixture::Server::start();
    let client = crate::test_support::client(&origin);
    let ui = Fixture::new(cx);
    ui.update(cx, |_, cx| {
        ui.view
            .update(cx, |view, _| install_s3_client(view, client));
    });
    ui.update(cx, |w, cx| {
        w.press("cmd-shift-o", cx);
    });
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        w.input("s3://photos/online.gga", cx);
        w.press("enter", cx);
        w.render_frame(cx);
        let token = {
            let view = ui.view.read(cx);
            let Some(Busy::Running { token, .. }) = &view.busy else {
                panic!("S3 open should be running");
            };
            assert!(view.focus.is_focused(w));
            token.clone()
        };
        w.press("escape", cx);
        assert!(token.check().is_err());
    });
    cx.run_until_parked();
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let view = ui.view.read(cx);
        assert!(view.busy.is_none());
        assert!(view.browser.is_none());
        assert!(
            view.s3_open
                .as_ref()
                .unwrap()
                .error
                .as_ref()
                .unwrap()
                .contains("cancelled")
        );
        assert!(view.s3_uri.read(cx).focus_handle(cx).is_focused(w));
    });
    assert!(origin.trace().is_empty());
}

#[gpui_kit::test]
fn invalid_s3_location_and_cold_archive_errors_stay_in_the_panel(cx: &mut TestAppContext) {
    let origin = crate::test_support::fixture::Server::start();
    let client = crate::test_support::client(&origin);
    let ui = Fixture::new(cx);
    ui.open(cx, "unicode.gga");
    ui.update(cx, |w, cx| w.input("caf", cx));
    ui.update(cx, |w, cx| {
        w.press("down", cx);
        w.press("down", cx);
        assert_eq!(ui.view.read(cx).selected, 1);
    });
    ui.update(cx, |_, cx| {
        ui.view
            .update(cx, |view, _| install_s3_client(view, client));
    });
    ui.update(cx, |w, cx| {
        w.press("cmd-shift-o", cx);
        w.input("photos/archive.gga", cx);
        w.press("enter", cx);
    });
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let view = ui.view.read(cx);
        assert!(view.busy.is_none());
        assert_eq!(view.browser.as_ref().unwrap().name, "unicode.gga");
        assert_eq!(view.filter.read(cx).value().as_ref(), "caf");
        assert_eq!(view.selected, 1);
        assert!(
            view.s3_open
                .as_ref()
                .unwrap()
                .error
                .as_ref()
                .unwrap()
                .contains("s3://")
        );
        let s3_uri = view.s3_uri.clone();
        s3_uri.update(cx, |input, cx| {
            input.set_value("s3://photos/cold.gga", w, cx);
        });
        w.press("enter", cx);
    });
    cx.run_until_parked();
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let view = ui.view.read(cx);
        assert!(view.busy.is_none());
        assert_eq!(view.browser.as_ref().unwrap().name, "unicode.gga");
        assert_eq!(view.filter.read(cx).value().as_ref(), "caf");
        assert_eq!(view.selected, 1);
        assert_eq!(view.page.total, 2);
        let error = view.s3_open.as_ref().unwrap().error.as_ref().unwrap();
        assert!(
            error.contains("cold storage") && error.contains(".ggi"),
            "{error}"
        );
        assert!(!error.contains("fixtureOnly"));
        w.press("escape", cx);
    });
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let view = ui.view.read(cx);
        assert!(view.s3_open.is_none());
        assert_eq!(view.browser.as_ref().unwrap().name, "unicode.gga");
        assert_eq!(view.filter.read(cx).value().as_ref(), "caf");
        assert_eq!(view.page.total, 2);
        assert_eq!(view.selected, 1);
        assert!(view.filter.read(cx).focus_handle(cx).is_focused(w));
    });
}

#[gpui_kit::test]
fn s3_input_ime_composition_does_not_submit_the_panel(cx: &mut TestAppContext) {
    let ui = Fixture::new(cx);
    ui.update(cx, |w, cx| w.press("cmd-shift-o", cx));
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let input = ui.view.read(cx).s3_uri.clone();
        let mut handler = ElementInputHandler::new(w.find("s3-uri").bounds(), input);
        handler.replace_and_mark_text_in_range(None, "東", Some(1..1), w, cx);
    });
    ui.update(cx, |w, cx| {
        assert!(ui.view.read(cx).s3_uri.read(cx).is_composing());
        w.press("enter", cx);
        let view = ui.view.read(cx);
        assert!(view.busy.is_none());
        assert!(view.s3_open.as_ref().unwrap().error.is_none());
        w.click("s3-cancel", cx);
    });
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let view = ui.view.read(cx);
        assert!(view.s3_open.is_none());
        assert!(view.focus.is_focused(w));
    });
}

#[test]
fn job_store_path_check_normalizes_parent_components() {
    let root = tempfile::tempdir().unwrap();
    let source = root.path().join("src");
    fs::create_dir(&source).unwrap();
    let inside = source.join("new/../jobs");
    assert!(
        super::check_job_store_outside_source(&inside, &source)
            .err()
            .unwrap()
            .to_string()
            .contains("choose a job store outside the source tree")
    );
    assert!(!inside.exists() && !source.join("new").exists());
    let outside = source.join("new/../../outside");
    let normalized = super::check_job_store_outside_source(&outside, &source).unwrap();
    assert_eq!(
        normalized,
        source
            .parent()
            .unwrap()
            .canonicalize()
            .unwrap()
            .join("outside")
    );
    assert!(!source.join("new").exists());
    #[cfg(unix)]
    {
        let link = source.join("link");
        std::os::unix::fs::symlink(&source, &link).unwrap();
        let via_link = source.join("new/../link/jobs");
        assert!(super::check_job_store_outside_source(&via_link, &source).is_err());
        assert!(!source.join("jobs").exists());
    }
}

#[test]
fn s3_location_parse_trims_optional_aws_settings_and_validates_extension() {
    let location =
        super::S3Location::parse(" s3://photos/online.gga ", " backup ", " eu-west-1 ").unwrap();
    assert_eq!(location.uri.bucket(), "photos");
    assert_eq!(location.uri.key(), "online.gga");
    assert_eq!(location.aws.profile.as_deref(), Some("backup"));
    assert_eq!(location.aws.region.as_deref(), Some("eu-west-1"));
    let automatic = super::S3Location::parse("s3://photos/album.ggi", " ", "").unwrap();
    assert_eq!(automatic.aws.profile, None);
    assert_eq!(automatic.aws.region, None);
    for invalid in ["", "https://photos/album.gga", "s3://photos/notes.txt"] {
        assert!(
            super::S3Location::parse(invalid, "", "").is_err(),
            "{invalid}"
        );
    }
    let destination =
        super::S3Location::parse_archive_destination("s3://photos/out.gga", "", "", false).unwrap();
    assert_eq!(destination.uri.key(), "out.gga");
    for invalid in ["s3://photos/out.ggi", "s3://photos/out.GGA", "s3://photos/"] {
        assert!(
            super::S3Location::parse_archive_destination(invalid, "", "", false).is_err(),
            "{invalid}"
        );
    }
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

#[gpui_kit::test]
fn independent_restore_does_not_bind_the_open_sibling_index(cx: &mut TestAppContext) {
    let origin = crate::test_support::fixture::Server::start();
    let ui = Fixture::new_sized(cx, 680., 480.);
    ui.update(cx, |w, cx| {
        ui.view.update(cx, |view, _| {
            install_s3_client(view, crate::test_support::client(&origin))
        });
        w.press("cmd-shift-o", cx);
        w.input("s3://photos/selection.ggi", cx);
        w.press("enter", cx);
    });
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        w.press("down", cx);
        w.press("shift-down", cx);
        assert_eq!(ui.view.read(cx).selected_ids(), vec![0, 1]);
        w.press("cmd-shift-o", cx);
        w.input("s3://photos/selection.gga", cx);
        let version = ui.view.read(cx).s3_version.clone();
        version.update(cx, |input, cx| input.set_value("older", w, cx));
        w.render_frame(cx);
        w.click("s3-restore", cx);
    });
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let panel = ui.view.read(cx).restores.panel.as_ref().unwrap();
        assert_eq!(panel.status.as_ref().unwrap().object.size, 301);
        assert!(panel.target.selected().is_none());
        w.press("escape", cx);
        assert_eq!(ui.view.read(cx).selected_ids(), vec![0, 1]);
    });
    let trace = origin.trace();
    let last = trace.last().unwrap();
    assert_eq!(last.method, "HEAD");
    assert!(last.path.contains("versionId=older"));
    assert!(trace.iter().all(|r| r.method != "POST"));
}

#[gpui_kit::test]
fn restore_review_is_read_only_and_relaunch_recovers_the_pinned_selection(cx: &mut TestAppContext) {
    use gaga_app::s3::{RestoreState, RestoreTier};
    let origin = crate::test_support::fixture::Server::start();
    let bookmarks = tempfile::tempdir().unwrap();
    let ui = Fixture::new(cx);
    ui.update(cx, |w, cx| {
        ui.view.update(cx, |view, _| {
            install_s3_client(view, crate::test_support::client(&origin));
            view.restores.dir = Some(bookmarks.path().to_owned());
        });
        w.press("cmd-shift-o", cx);
        w.input("s3://photos/selection.ggi", cx);
        let profile = ui.view.read(cx).s3_profile.clone();
        profile.update(cx, |input, cx| input.set_value("restore-role", w, cx));
        w.press("enter", cx);
    });
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        w.press("down", cx);
        w.press("down", cx);
        w.press("down", cx);
        w.press("shift-down", cx);
        assert_eq!(ui.view.read(cx).selected_ids(), vec![2, 3]);
        assert!(!ui.view.read(cx).can_extract());
        w.click("index-restore", cx);
    });
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let panel = ui.view.read(cx).restores.panel.as_ref().unwrap();
        assert_eq!(panel.target.uri, "s3://photos/selection.gga");
        assert!(panel.target.version.is_none());
        assert_eq!(
            panel.status.as_ref().unwrap().object.version_id.as_deref(),
            Some("original")
        );
        assert_eq!(panel.target.selected(), Some((2, 2)));
        let status = panel.status.as_ref().unwrap();
        assert_eq!(status.object.size, 716);
        assert_eq!(status.state, RestoreState::Cold);
        assert_eq!(panel.options.tier, RestoreTier::Bulk);
        assert_eq!(panel.options.days, 1);
        w.press("enter", cx);
        w.press("escape", cx);
        assert_eq!(ui.view.read(cx).selected_ids(), vec![2, 3]);
        w.render_frame(cx);
        w.click("index-restore", cx);
    });
    let trace = origin.trace();
    assert!(
        trace
            .iter()
            .all(|r| (r.method == "GET" && r.path.contains(".ggi"))
                || (r.method == "HEAD" && r.path.contains("selection.gga")))
    );
    assert_eq!(fs::read_dir(bookmarks.path()).unwrap().count(), 0);
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        w.click("restore-standard", cx);
        w.click("restore-more", cx);
        w.click("restore-request", cx);
    });
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let panel = ui.view.read(cx).restores.panel.as_ref().unwrap();
        assert_eq!(
            panel.status.as_ref().unwrap().state,
            RestoreState::Restoring
        );
        assert!(!panel.can_submit());
        w.click("restore-refresh", cx);
    });
    ui.update(cx, |w, cx| {
        let view = ui.view.read(cx);
        assert_eq!(
            view.restores.bookmarks[0].state,
            Some(RestoreState::Restoring)
        );
        w.press("escape", cx);
    });
    let saved = fs::read_dir(bookmarks.path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let json = fs::read_to_string(&saved).unwrap();
    assert!(json.contains("original") && json.contains("restore-role"));
    assert!(!json.contains("TESTKEY") && !json.contains("fixtureOnly") && !json.contains("p/x"));
    let trace = origin.trace();
    let post = trace.iter().find(|r| r.method == "POST").unwrap();
    assert!(post.path.contains("versionId=original"));
    let xml = post.restore_xml.as_ref().unwrap();
    assert!(xml.contains("<Days>2</Days>") && xml.contains("<Tier>Standard</Tier>"));
    let before_restart = trace.len();
    origin
        .restored
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let mut seen = None;
    ui.update(cx, |w, cx| {
        ui.view.update(cx, |view, cx| {
            *view = Desktop::new(w, cx);
            view.restores.dir = Some(bookmarks.path().to_owned());
            seen = Some(install_s3_client_recording(
                view,
                crate::test_support::client(&origin),
            ));
            view.load_restores(cx);
        });
    });
    assert_eq!(origin.trace().len(), before_restart + 1);
    assert_eq!(origin.trace().last().unwrap().method, "HEAD");
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        assert_eq!(
            ui.view.read(cx).restores.bookmarks[0].state,
            Some(RestoreState::Restored)
        );
        w.click("restore-list", cx);
        w.render_frame(cx);
        w.click("restore-review-0", cx);
    });
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let panel = ui.view.read(cx).restores.panel.as_ref().unwrap();
        assert!(
            panel
                .status
                .as_ref()
                .unwrap()
                .expiration()
                .unwrap()
                .contains("2099")
        );
        assert!(!panel.can_submit());
        w.click("restore-open", cx);
    });
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let view = ui.view.read(cx);
        assert!(view.restores.panel.is_none());
        assert_eq!(view.selected_ids(), vec![2, 3]);
        assert_eq!(view.page.total, 2);
        assert_eq!(view.page.rows[0].path, "p/x");
        assert!(view.focus.is_focused(w));
        w.press("down", cx);
        assert_eq!(ui.view.read(cx).selected_ids(), vec![2, 3]);
        w.press("enter", cx);
    });
    let out = tempfile::tempdir().unwrap();
    let path = out.path().to_owned();
    cx.simulate_path_prompt_response(move |_| Some(vec![path]));
    cx.run_until_parked();
    assert_eq!(fs::read(out.path().join("p/x")).unwrap(), b"x");
    assert_eq!(fs::read(out.path().join("p/y")).unwrap(), b"y");
    assert!(!out.path().join("p-").exists());
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        w.click("show-all", cx);
        assert_eq!(ui.view.read(cx).page.total, 5);
        w.click("restore-list", cx);
        w.render_frame(cx);
        w.click("restore-forget-0", cx);
    });
    assert!(!saved.exists());
    assert!(
        seen.unwrap()
            .lock()
            .unwrap()
            .iter()
            .all(|aws| aws.profile.as_deref() == Some("restore-role"))
    );
    let trace = origin.trace();
    assert_eq!(trace.iter().filter(|r| r.method == "POST").count(), 1);
    assert!(
        trace[before_restart..]
            .iter()
            .all(|r| r.path.contains("versionId=original"))
    );
}

#[gpui_kit::test]
fn restore_from_uri_handles_expiration_and_lost_responses_without_resubmission(
    cx: &mut TestAppContext,
) {
    use gaga_app::s3::RestoreState;
    let origin = crate::test_support::fixture::Server::start();
    let dir = tempfile::tempdir().unwrap();
    let ui = Fixture::new_sized(cx, 680., 480.);
    ui.update(cx, |_, cx| {
        ui.view.update(cx, |view, _| {
            install_s3_client(view, crate::test_support::client(&origin));
            view.restores.dir = Some(dir.path().to_owned());
        });
    });
    for (name, expected) in [
        ("online", RestoreState::Online),
        ("past", RestoreState::Expired),
        ("lost", RestoreState::Cold),
    ] {
        ui.update(cx, |w, cx| {
            w.press("cmd-shift-o", cx);
            w.input(&format!("s3://photos/{name}.gga"), cx);
            let version = ui.view.read(cx).s3_version.clone();
            version.update(cx, |input, cx| input.set_value("original", w, cx));
            w.render_frame(cx);
            w.click("s3-restore", cx);
        });
        ui.update(cx, |w, cx| {
            w.render_frame(cx);
            let panel = ui.view.read(cx).restores.panel.as_ref().unwrap();
            assert_eq!(panel.status.as_ref().unwrap().state, expected);
            assert_eq!(panel.can_submit(), name != "online");
            if name == "lost" {
                w.click("restore-request", cx);
            } else {
                w.press("escape", cx);
            }
        });
    }
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let panel = ui.view.read(cx).restores.panel.as_ref().unwrap();
        let error = panel.error.as_deref().unwrap();
        assert!(error.contains("Refresh status") && !error.contains("fixtureOnly"));
        assert!(panel.target.file.as_ref().unwrap().exists());
        assert!(!panel.can_submit());
        w.press("enter", cx);
        w.click("restore-refresh", cx);
    });
    let trace = origin.trace();
    assert!(trace.iter().all(|r| r.path.contains("versionId=original")));
    assert_eq!(trace.iter().filter(|r| r.method == "POST").count(), 1);
    assert_eq!(trace.last().unwrap().method, "HEAD");
}

#[gpui_kit::test]
fn restore_local_index_checks_the_archive_and_counts_overlapping_selections_once(
    cx: &mut TestAppContext,
) {
    let origin = crate::test_support::fixture::Server::start();
    let ui = Fixture::new(cx);
    ui.open(cx, "multipage.ggi");
    ui.update(cx, |w, cx| {
        ui.view.update(cx, |view, _| {
            install_s3_client(view, crate::test_support::client(&origin))
        });
        w.press("down", cx);
        w.press("space", cx);
        w.press("down", cx);
        w.press("down", cx);
        w.press("space", cx);
        assert_eq!(ui.view.read(cx).selected_ids(), vec![0, 2]);
        w.render_frame(cx);
        w.click("index-restore", cx);
        w.render_frame(cx);
        assert!(origin.trace().is_empty());
        w.input("s3://photos/lifecycle.gga", cx);
        w.press("enter", cx);
    });
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let panel = ui.view.read(cx).restores.panel.as_ref().unwrap();
        assert!(!panel.can_submit());
        assert!(panel.error.as_ref().unwrap().contains("does not match"));
        w.click("restore-edit", cx);
        w.render_frame(cx);
        let view = ui.view.read(cx);
        assert!(view.s3_open.as_ref().unwrap().restore_index);
        let uri = view.s3_uri.clone();
        let profile = view.s3_profile.clone();
        uri.update(cx, |input, cx| {
            input.set_value("s3://photos/selection.gga", w, cx)
        });
        profile.update(cx, |input, cx| input.set_value("restore-profile", w, cx));
        w.click("s3-restore", cx);
    });
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let panel = ui.view.read(cx).restores.panel.as_ref().unwrap();
        assert_eq!(panel.target.selected(), Some((2, 2)));
        assert_eq!(panel.target.profile.as_deref(), Some("restore-profile"));
        assert!(panel.can_submit());
        w.press("escape", cx);
        assert_eq!(ui.view.read(cx).selected_ids(), vec![0, 2]);
    });
    assert_eq!(origin.trace().len(), 2);
    assert!(origin.trace().iter().all(|r| r.method == "HEAD"));
}

#[gpui_kit::test]
fn restore_preflight_errors_allow_a_fresh_review_without_a_bookmark(cx: &mut TestAppContext) {
    let origin = crate::test_support::fixture::Server::start();
    let dir = tempfile::tempdir().unwrap();
    let ui = Fixture::new(cx);
    ui.update(cx, |w, cx| {
        ui.view.update(cx, |view, _| {
            install_s3_client(view, crate::test_support::client(&origin));
            view.restores.dir = Some(dir.path().into());
        });
        w.press("cmd-shift-o", cx);
        w.input("s3://photos/replaceable.gga", cx);
        w.render_frame(cx);
        w.click("s3-restore", cx);
    });
    origin
        .restored
        .store(true, std::sync::atomic::Ordering::SeqCst);
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        w.click("restore-request", cx);
    });
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let view = ui.view.read(cx);
        let panel = view.restores.panel.as_ref().unwrap();
        assert!(panel.error.as_ref().unwrap().contains("changed"));
        assert!(panel.warning.is_none() && panel.target.file.is_none());
        assert!(view.restores.bookmarks.is_empty());
        w.click("restore-refresh", cx);
    });
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let panel = ui.view.read(cx).restores.panel.as_ref().unwrap();
        assert_eq!(
            panel.status.as_ref().unwrap().object.etag.as_deref(),
            Some("\"v2\"")
        );
        ui.view.update(cx, |view, _| {
            view.s3_client_factory = Some(Arc::new(|_| {
                Err(gaga_app::Error::new(
                    gaga_app::ErrorKind::Unavailable,
                    "test client",
                ))
            }));
        });
        w.click("restore-request", cx);
    });
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let panel = ui.view.read(cx).restores.panel.as_ref().unwrap();
        assert!(panel.error.is_some() && panel.warning.is_none() && panel.target.file.is_none());
        w.click("restore-edit", cx);
        assert!(ui.view.read(cx).s3_open.is_some());
    });
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    assert!(origin.trace().iter().all(|r| r.method == "HEAD"));
}

#[gpui_kit::test]
fn restore_edit_keeps_only_explicit_versions_and_skips_a_now_available_archive(
    cx: &mut TestAppContext,
) {
    let origin = crate::test_support::fixture::Server::start();
    let dir = tempfile::tempdir().unwrap();
    let ui = Fixture::new(cx);
    ui.update(cx, |w, cx| {
        ui.view.update(cx, |view, _| {
            install_s3_client(view, crate::test_support::client(&origin));
            view.restores.dir = Some(dir.path().into());
        });
        w.press("cmd-shift-o", cx);
        w.input("s3://photos/lifecycle.gga", cx);
        w.render_frame(cx);
        w.click("s3-restore", cx);
    });
    for version in ["", "original"] {
        ui.update(cx, |w, cx| {
            w.render_frame(cx);
            w.click("restore-edit", cx);
            w.render_frame(cx);
            let field = ui.view.read(cx).s3_version.clone();
            assert_eq!(field.read(cx).value().as_ref(), version);
            field.update(cx, |input, cx| input.set_value("original", w, cx));
            w.click("s3-restore", cx);
        });
    }
    origin
        .restored
        .store(true, std::sync::atomic::Ordering::SeqCst);
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        w.click("restore-request", cx);
    });
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        let panel = view.restores.panel.as_ref().unwrap();
        assert!(panel.status.as_ref().unwrap().state.available());
        assert!(panel.warning.is_none() && panel.target.file.is_none());
        assert!(view.restores.bookmarks.is_empty());
    });
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    assert!(origin.trace().iter().all(|r| r.method == "HEAD"));
}

#[gpui_kit::test]
fn restore_retry_clears_the_previous_bookmark_warning(cx: &mut TestAppContext) {
    let origin = crate::test_support::fixture::Server::start();
    let dir = tempfile::tempdir().unwrap();
    let ui = Fixture::new(cx);
    ui.update(cx, |w, cx| {
        ui.view.update(cx, |view, _| {
            install_s3_client(view, crate::test_support::client(&origin));
            view.restores.dir = None;
        });
        w.press("cmd-shift-o", cx);
        w.input("s3://photos/lost.gga", cx);
        w.render_frame(cx);
        w.click("s3-restore", cx);
    });
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        w.click("restore-request", cx);
    });
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let panel = ui.view.read(cx).restores.panel.as_ref().unwrap();
        assert!(panel.error.is_some() && panel.warning.is_some());
        assert_eq!(panel.target.observed_version(), Some("original"));
        ui.view.update(cx, |view, _| {
            view.restores.dir = Some(dir.path().to_owned())
        });
        w.click("restore-refresh", cx);
    });
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        w.click("restore-request", cx);
    });
    ui.update(cx, |_, cx| {
        let panel = ui.view.read(cx).restores.panel.as_ref().unwrap();
        assert!(panel.target.file.as_ref().unwrap().exists());
        assert!(panel.warning.is_none());
        assert!(panel.error.is_some());
    });
}

#[gpui_kit::test]
fn repeated_restore_requests_keep_one_bookmark_per_archive(cx: &mut TestAppContext) {
    let origin = crate::test_support::fixture::Server::start();
    let dir = tempfile::tempdir().unwrap();
    let ui = Fixture::new(cx);
    ui.update(cx, |_, cx| {
        ui.view.update(cx, |view, _| {
            install_s3_client(view, crate::test_support::client(&origin));
            view.restores.dir = Some(dir.path().to_owned());
        });
    });
    for (name, profile, count) in [
        ("lost", "first-role", 1),
        ("denied", "first-role", 2),
        ("lost", "second-role", 2),
    ] {
        ui.update(cx, |w, cx| {
            w.press("cmd-shift-o", cx);
            w.input(&format!("s3://photos/{name}.gga"), cx);
            let field = ui.view.read(cx).s3_profile.clone();
            field.update(cx, |input, cx| input.set_value(profile, w, cx));
            w.render_frame(cx);
            w.click("s3-restore", cx);
        });
        ui.update(cx, |w, cx| {
            w.render_frame(cx);
            w.click("restore-request", cx);
        });
        ui.update(cx, |w, cx| {
            let view = ui.view.read(cx);
            let panel = view.restores.panel.as_ref().unwrap();
            assert!(panel.error.is_some() && panel.warning.is_none());
            assert!(panel.target.file.as_ref().unwrap().exists());
            assert_eq!(view.restores.bookmarks.len(), count, "{name}");
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), count, "{name}");
            w.press("escape", cx);
        });
    }
    let posts = origin.trace().iter().filter(|r| r.method == "POST").count();
    assert_eq!(posts, 3);
    // The list must match the files, or a replaced entry would return on relaunch.
    ui.update(cx, |w, cx| {
        ui.view.update(cx, |view, cx| {
            *view = Desktop::new(w, cx);
            view.restores.dir = Some(dir.path().to_owned());
            install_s3_client(view, crate::test_support::client(&origin));
            view.load_restores(cx);
        });
    });
    ui.update(cx, |_, cx| {
        let saved: Vec<_> = ui
            .view
            .read(cx)
            .restores
            .bookmarks
            .iter()
            .map(|b| (b.target.uri.as_str(), b.target.profile.as_deref()))
            .collect();
        assert_eq!(
            saved,
            [
                ("s3://photos/denied.gga", Some("first-role")),
                ("s3://photos/lost.gga", Some("second-role")),
            ]
        );
    });
}

fn pick_upload(ui: &Fixture, cx: &mut TestAppContext, path: &Path) {
    ui.update(cx, |w, cx| w.press("cmd-u", cx));
    cx.simulate_path_prompt_response(|options| {
        assert!(options.files && !options.directories && !options.multiple);
        Some(vec![path.to_owned()])
    });
    cx.run_until_parked();
}

fn advance_s3_panel(ui: &Fixture, cx: &mut TestAppContext) {
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        w.click("create-destination", cx);
    });
}

#[gpui_kit::test]
fn upload_picker_reviews_resolved_keys_then_uploads_unchanged(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("copy.gga");
    fs::copy(vector("single.gga"), &path).unwrap();
    fs::write(path.with_extension("ggi"), "ignore this stale index").unwrap();
    let server = crate::test_support::upload_fixture::Server::start();
    let client = crate::test_support::upload_client(&server);
    let ui = Fixture::new_sized(cx, 1000., 900.);
    ui.update(cx, |_, cx| {
        ui.view
            .update(cx, |view, _| install_s3_client(view, client));
    });
    pick_upload(&ui, cx, &path);
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        assert!(w.find_all_by_label("Auto").is_empty());
        assert!(w.find_all_by_label("Local file").is_empty());
        w.input("s3://photos/backup/", cx);
    });
    advance_s3_panel(&ui, cx);
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let options = ui.view.read(cx).create_options.as_ref().unwrap();
        let estimate = options.s3_estimate.as_ref().unwrap();
        assert_eq!(estimate.archive(), "s3://photos/backup/copy.gga");
        assert_eq!(estimate.index(), "s3://photos/backup/copy.ggi");
        assert_eq!(
            estimate.max_archive_bytes,
            fs::metadata(&path).unwrap().len()
        );
        assert_eq!(
            estimate.max_index_bytes,
            fs::metadata(vector("single.ggi")).unwrap().len()
        );
        assert_eq!(w.find_all_by_label("Start Upload").len(), 1);
        w.click("storage-standard", cx);
        assert!(
            ui.view
                .read(cx)
                .create_options
                .as_ref()
                .unwrap()
                .s3_estimate
                .is_none()
        );
    });
    advance_s3_panel(&ui, cx);
    assert!(server.state.lock().unwrap().events.is_empty());
    advance_s3_panel(&ui, cx);
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        assert!(
            view.notice
                .as_ref()
                .unwrap()
                .contains("Uploaded s3://photos/backup/copy.gga"),
            "{:?}",
            view.notice
        );
        let browser = view.browser.as_ref().unwrap();
        assert_eq!(browser.name, "s3://photos/backup/copy.gga");
        assert!(browser.local_archive().is_none());
    });
    let state = server.state.lock().unwrap();
    assert_eq!(
        state.objects["backup/copy.gga"].data,
        fs::read(vector("single.gga")).unwrap()
    );
    assert_eq!(
        state.objects["backup/copy.ggi"].data,
        fs::read(vector("single.ggi")).unwrap()
    );
    assert!(
        state.objects["backup/copy.gga"]
            .headers
            .contains("x-amz-storage-class: STANDARD")
    );
    assert_eq!(
        fs::read_to_string(path.with_extension("ggi")).unwrap(),
        "ignore this stale index"
    );
}

#[gpui_kit::test]
fn upload_open_archive_creates_resumable_job_and_opens_deep_index(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let server = crate::test_support::upload_fixture::Server::start();
    let client = crate::test_support::upload_client(&server);
    let ui = Fixture::new_sized(cx, 1000., 900.);
    ui.open(cx, "unicode.gga");
    ui.update(cx, |w, cx| {
        ui.view.update(cx, |view, _| {
            view.jobs_dir = Some(root.path().to_owned());
            install_s3_client(view, client);
        });
        w.input("caf", cx);
        w.render_frame(cx);
        w.click("upload-current", cx);
    });
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        w.input("s3://photos/cold.gga", cx);
        w.click("resumable", cx);
    });
    advance_s3_panel(&ui, cx);
    let jobs = UploadJobs::new(root.path()).unwrap();
    assert!(jobs.list().unwrap().is_empty());
    assert!(server.state.lock().unwrap().events.is_empty());
    advance_s3_panel(&ui, cx);
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        assert_eq!(
            view.browser.as_ref().unwrap().name,
            "s3://photos/cold.ggi",
            "{:?}",
            view.notice
        );
        assert!(view.notice.as_ref().unwrap().contains("Uploaded"));
        assert!(view.has_detached_index());
    });
    let jobs = jobs.list().unwrap();
    assert_eq!(jobs.len(), 1);
    assert!(!jobs[0].direct_pack);
    assert_eq!(jobs[0].phase, JobPhase::Completed);
    let state = server.state.lock().unwrap();
    assert_eq!(
        state.objects["cold.gga"].data,
        fs::read(vector("unicode.gga")).unwrap()
    );
    assert_eq!(
        state.objects["cold.ggi"].data,
        fs::read(vector("unicode.ggi")).unwrap()
    );
    assert!(
        state.objects["cold.gga"]
            .headers
            .contains("x-amz-storage-class: DEEP_ARCHIVE")
    );
    assert!(
        state.objects["cold.ggi"]
            .headers
            .contains("x-amz-storage-class: STANDARD")
    );
    assert!(!state.events.iter().any(|event| event == "GET cold.gga"));
}

#[gpui_kit::test]
fn resumable_upload_estimate_reports_missing_or_non_file_source(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("copy.gga");
    fs::copy(vector("single.gga"), &path).unwrap();
    let server = crate::test_support::upload_fixture::Server::start();
    let client = crate::test_support::upload_client(&server);
    let ui = Fixture::new_sized(cx, 1000., 900.);
    ui.update(cx, |_, cx| {
        ui.view.update(cx, |view, _| {
            view.jobs_dir = Some(root.path().join("jobs"));
            install_s3_client(view, client);
        });
    });
    pick_upload(&ui, cx, &path);
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        w.input("s3://photos/", cx);
        w.click("resumable", cx);
    });
    fs::remove_file(&path).unwrap();
    advance_s3_panel(&ui, cx);
    ui.update(cx, |_, cx| {
        let options = ui.view.read(cx).create_options.as_ref().unwrap();
        assert!(options.s3_estimate.is_none());
        assert_eq!(
            options.error.as_deref(),
            Some("The selected path no longer exists.")
        );
    });

    fs::create_dir(&path).unwrap();
    ui.update(cx, |_, cx| {
        ui.view
            .update(cx, |view, _| view.jobs_dir = Some(path.join("jobs")));
    });
    advance_s3_panel(&ui, cx);
    ui.update(cx, |_, cx| {
        let options = ui.view.read(cx).create_options.as_ref().unwrap();
        assert!(options.s3_estimate.is_none());
        assert_eq!(
            options.error.as_deref(),
            Some("Choose a regular .gga file to upload.")
        );
    });
    assert!(server.state.lock().unwrap().events.is_empty());
}

#[gpui_kit::test]
fn upload_rejects_replaced_source_after_review(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("copy.gga");
    let jobs_dir = root.path().join("jobs");
    let server = crate::test_support::upload_fixture::Server::start();
    let client = crate::test_support::upload_client(&server);
    let ui = Fixture::new_sized(cx, 1000., 900.);
    ui.update(cx, |_, cx| {
        ui.view.update(cx, |view, _| {
            view.jobs_dir = Some(jobs_dir.clone());
            install_s3_client(view, client);
        });
    });
    fs::copy(vector("single.gga"), &path).unwrap();
    for resumable in [false, true] {
        pick_upload(&ui, cx, &path);
        ui.update(cx, |w, cx| {
            w.render_frame(cx);
            w.input("s3://photos", cx);
            if resumable {
                w.click("resumable", cx);
            }
        });
        advance_s3_panel(&ui, cx);
        let replacement = root.path().join("new.gga");
        fs::copy(vector("single.gga"), &replacement).unwrap();
        fs::rename(replacement, &path).unwrap();
        advance_s3_panel(&ui, cx);
        ui.update(cx, |_, cx| {
            let view = ui.view.read(cx);
            assert!(
                view.notice
                    .as_ref()
                    .is_some_and(|msg| msg.contains("changed after review")),
                "{:?}",
                view.notice
            );
        });
        assert!(server.state.lock().unwrap().events.is_empty());
    }
    assert!(
        UploadJobs::new(jobs_dir)
            .unwrap()
            .list()
            .unwrap()
            .is_empty()
    );
}

#[gpui_kit::test]
fn upload_requires_an_archive_and_a_valid_embedded_index(cx: &mut TestAppContext) {
    let ui = Fixture::new_sized(cx, 680., 520.);
    let server = crate::test_support::upload_fixture::Server::start();
    let client = crate::test_support::upload_client(&server);
    ui.update(cx, |w, cx| {
        ui.view
            .update(cx, |view, _| install_s3_client(view, client));
        w.render_frame(cx);
        w.click("upload-archive", cx);
    });
    cx.simulate_path_prompt_response(|_| Some(vec![vector("single.ggi")]));
    cx.run_until_parked();
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        assert!(view.create_options.is_none());
        assert!(view.notice.as_ref().unwrap().contains(".gga"));
    });
    ui.open(cx, "single.ggi");
    ui.update(cx, |w, cx| {
        assert!(w.find_all_by_label("Upload to S3…").is_empty());
        w.press("cmd-u", cx);
    });
    cx.simulate_path_prompt_response(|_| None);
    cx.run_until_parked();
    pick_upload(&ui, cx, &vector("invalid/footer.gga"));
    ui.update(cx, |w, cx| w.input("s3://photos/out.gga", cx));
    advance_s3_panel(&ui, cx);
    ui.update(cx, |w, cx| {
        let view = ui.view.read(cx);
        let options = view.create_options.as_ref().unwrap();
        assert!(options.s3_estimate.is_none());
        assert!(options.error.is_some());
        assert_eq!(view.browser.as_ref().unwrap().name, "single.ggi");
        w.press("escape", cx);
    });
    assert!(server.state.lock().unwrap().events.is_empty());
}

#[gpui_kit::test]
fn upload_open_archive_rejects_a_different_listing_before_review(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("local.gga");
    fs::copy(vector("single.gga"), &path).unwrap();
    let server = crate::test_support::upload_fixture::Server::start();
    let client = crate::test_support::upload_client(&server);
    let ui = Fixture::new(cx);
    ui.drop_file(cx, path.clone());
    fs::copy(vector("unicode.gga"), &path).unwrap();
    ui.update(cx, |w, cx| {
        ui.view
            .update(cx, |view, _| install_s3_client(view, client));
        w.render_frame(cx);
        w.click("upload-current", cx);
    });
    ui.update(cx, |w, cx| w.input("s3://photos/", cx));
    advance_s3_panel(&ui, cx);
    ui.update(cx, |_, cx| {
        let options = ui.view.read(cx).create_options.as_ref().unwrap();
        assert!(options.s3_estimate.is_none());
        assert!(options.error.as_ref().unwrap().contains("Reopen"));
    });
    assert!(server.state.lock().unwrap().events.is_empty());
}

fn click_s3(ui: &Fixture, cx: &mut TestAppContext, id: &'static str) {
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        w.click(id, cx);
    });
}

#[gpui_kit::test]
fn s3_browser_navigates_pages_and_opens_a_literal_index(cx: &mut TestAppContext) {
    let origin = crate::test_support::fixture::Server::start();
    let ui = Fixture::new_sized(cx, 680., 480.);
    let mut seen = None;
    ui.update(cx, |w, cx| {
        ui.view.update(cx, |view, _| {
            seen = Some(install_s3_client_recording(
                view,
                crate::test_support::client(&origin),
            ));
        });
        w.press("cmd-shift-o", cx);
        w.input("s3://photos", cx);
        let view = ui.view.read(cx);
        let profile = view.s3_profile.clone();
        let region = view.s3_region.clone();
        profile.update(cx, |input, cx| input.set_value("backup", w, cx));
        region.update(cx, |input, cx| input.set_value("eu-west-1", w, cx));
    });
    click_s3(&ui, cx, "s3-open");
    ui.update(cx, |_, cx| {
        let panel = ui.view.read(cx).s3_open.as_ref().unwrap();
        let folder = panel.folder.as_ref().unwrap();
        assert_eq!(folder.address.uri, "s3://photos/");
        assert_eq!(folder.page.folders, ["albums/", "denied/"]);
        assert_eq!(folder.page.objects.len(), 1);
        assert_eq!(folder.page.objects[0].storage_class, "DEEP_ARCHIVE");
    });
    click_s3(&ui, cx, "s3-next");
    ui.update(cx, |_, cx| {
        let folder = ui
            .view
            .read(cx)
            .s3_open
            .as_ref()
            .unwrap()
            .folder
            .as_ref()
            .unwrap();
        assert_eq!(folder.page.objects[0].key, "online.gga");
        assert_eq!(folder.history.len(), 1);
    });
    click_s3(&ui, cx, "s3-previous");
    click_s3(&ui, cx, "s3-folder-1");
    ui.update(cx, |_, cx| {
        let panel = ui.view.read(cx).s3_open.as_ref().unwrap();
        assert!(panel.error.as_ref().unwrap().contains("access denied"));
        assert_eq!(panel.folder.as_ref().unwrap().address.uri, "s3://photos/");
    });
    click_s3(&ui, cx, "s3-folder-0");
    click_s3(&ui, cx, "s3-up");
    click_s3(&ui, cx, "s3-folder-0");
    click_s3(&ui, cx, "s3-refresh");
    let trace = origin.trace();
    assert_eq!(trace.len(), 8);
    assert!(
        trace
            .iter()
            .all(|r| r.method == "GET" && r.path.contains("list-type=2"))
    );
    click_s3(&ui, cx, "s3-object-0");
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        let browser = view.browser.as_ref().unwrap();
        assert_eq!(browser.name, "s3://photos/albums/Фото %2F.ggi");
        assert_eq!(browser.report.pairing, Pairing::Unchecked);
        assert_eq!(
            view.index_aws.as_ref().unwrap().profile.as_deref(),
            Some("backup")
        );
    });
    let requests = origin.trace().len();
    click_s3(&ui, cx, "back-to-s3");
    assert_eq!(origin.trace().len(), requests);
    ui.update(cx, |w, cx| w.press("backspace", cx));
    ui.update(cx, |w, cx| w.press("pagedown", cx));
    ui.update(cx, |w, cx| {
        w.press("down", cx);
        w.press("enter", cx);
    });
    ui.update(cx, |_, cx| {
        assert_eq!(
            ui.view.read(cx).browser.as_ref().unwrap().name,
            "s3://photos/online.gga"
        );
    });
    assert!(
        seen.unwrap()
            .lock()
            .unwrap()
            .iter()
            .all(|aws| aws.profile.as_deref() == Some("backup")
                && aws.region.as_deref() == Some("eu-west-1"))
    );
    assert!(
        !origin
            .trace()
            .iter()
            .any(|r| r.method == "POST" || r.path.contains("cold.gga"))
    );
}

#[gpui_kit::test]
fn s3_browser_restore_is_an_explicit_head_only_review(cx: &mut TestAppContext) {
    let origin = crate::test_support::fixture::Server::start();
    let ui = Fixture::new(cx);
    ui.update(cx, |w, cx| {
        ui.view.update(cx, |view, _| {
            install_s3_client(view, crate::test_support::client(&origin))
        });
        w.press("cmd-shift-o", cx);
        w.input("s3://photos/", cx);
        w.press("enter", cx);
    });
    click_s3(&ui, cx, "s3-review-0");
    ui.update(cx, |_, cx| {
        let panel = ui.view.read(cx).restores.panel.as_ref().unwrap();
        assert_eq!(panel.target.uri, "s3://photos/cold.gga");
        assert!(panel.status.is_some());
    });
    let trace = origin.trace();
    assert_eq!(trace.len(), 2);
    assert_eq!(trace[1].method, "HEAD");
}

#[gpui_kit::test]
fn saved_locations_survive_relaunch_and_update_the_upload_estimate(cx: &mut TestAppContext) {
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("config/locations.json");
    let origin = crate::test_support::fixture::Server::start();
    let ui = Fixture::new(cx);
    ui.update(cx, |w, cx| {
        ui.view.update(cx, |view, _| {
            view.locations.file = Some(file.clone());
            install_s3_client(view, crate::test_support::client(&origin));
        });
        w.press("cmd-shift-o", cx);
        w.input("s3://photos/albums/", cx);
        let profile = ui.view.read(cx).s3_profile.clone();
        let region = ui.view.read(cx).s3_region.clone();
        profile.update(cx, |input, cx| input.set_value("backup", w, cx));
        region.update(cx, |input, cx| input.set_value("eu-west-1", w, cx));
    });
    click_s3(&ui, cx, "s3-save");
    ui.update(cx, |w, cx| w.input("Family", cx));
    click_s3(&ui, cx, "location-save");
    #[cfg(unix)]
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let contents = fs::read_to_string(&file).unwrap();
    assert!(contents.contains("Family") && !contents.contains("fixtureOnly"));
    let ui = Fixture::new_sized(cx, 1000., 900.);
    ui.update(cx, |w, cx| {
        ui.view.update(cx, |view, _| {
            view.locations.file = Some(file.clone());
            install_s3_client(view, crate::test_support::client(&origin));
        });
        w.press("cmd-shift-o", cx);
    });
    click_s3(&ui, cx, "s3-saved");
    click_s3(&ui, cx, "use-location-0");
    ui.update(cx, |w, cx| {
        let view = ui.view.read(cx);
        assert_eq!(view.s3_uri.read(cx).value().as_ref(), "s3://photos/albums/");
        assert_eq!(view.s3_region.read(cx).value().as_ref(), "eu-west-1");
        w.press("escape", cx);
    });
    pick_upload(&ui, cx, &vector("single.gga"));
    ui.update(cx, |w, cx| w.input("s3://other/", cx));
    advance_s3_panel(&ui, cx);
    click_s3(&ui, cx, "s3-saved");
    click_s3(&ui, cx, "use-location-0");
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        assert!(view.create_options.as_ref().unwrap().s3_estimate.is_none());
        assert_eq!(view.create_s3_profile.read(cx).value().as_ref(), "backup");
    });
    advance_s3_panel(&ui, cx);
    ui.update(cx, |w, cx| {
        let estimate = ui
            .view
            .read(cx)
            .create_options
            .as_ref()
            .unwrap()
            .s3_estimate
            .as_ref()
            .unwrap();
        assert_eq!(estimate.archive(), "s3://photos/albums/single.gga");
        assert_eq!(estimate.target.aws.region.as_deref(), Some("eu-west-1"));
        w.press("escape", cx);
    });
    ui.update(cx, |w, cx| w.press("cmd-shift-o", cx));
    click_s3(&ui, cx, "s3-saved");
    click_s3(&ui, cx, "forget-location-0");
    assert_eq!(fs::read_to_string(&file).unwrap(), contents);
    click_s3(&ui, cx, "forget-location-0");
    assert_eq!(fs::read_to_string(&file).unwrap(), "{}");
    assert!(origin.trace().is_empty());
}

#[gpui_kit::test]
fn s3_browser_rejects_versions_for_folders_and_can_cancel_listing(cx: &mut TestAppContext) {
    let origin = crate::test_support::fixture::Server::start();
    let ui = Fixture::new(cx);
    ui.update(cx, |w, cx| {
        ui.view.update(cx, |view, _| {
            install_s3_client(view, crate::test_support::client(&origin))
        });
        w.press("cmd-shift-o", cx);
        w.input("s3://photos/", cx);
        let field = ui.view.read(cx).s3_version.clone();
        field.update(cx, |input, cx| input.set_value("v1", w, cx));
        w.press("enter", cx);
        let panel = ui.view.read(cx).s3_open.as_ref().unwrap();
        assert!(panel.error.as_ref().unwrap().contains("version ID"));
        field.update(cx, |input, cx| input.set_value("", w, cx));
        w.press("enter", cx);
        assert!(ui.view.read(cx).busy.is_some());
        w.press("escape", cx);
    });
    ui.update(cx, |_, cx| {
        let view = ui.view.read(cx);
        let panel = view.s3_open.as_ref().unwrap();
        assert!(panel.folder.is_none());
        assert!(panel.error.as_ref().unwrap().contains("cancelled"));
        assert!(view.busy.is_none());
    });
    assert!(origin.trace().is_empty());
}

#[gpui_kit::test]
fn editing_a_saved_name_invalidates_overwrite_confirmation(cx: &mut TestAppContext) {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("locations.json");
    let ui = Fixture::new(cx);
    ui.update(cx, |w, cx| {
        ui.view
            .update(cx, |view, _| view.locations.file = Some(file.clone()));
        w.press("cmd-shift-o", cx);
        w.input("s3://photos/", cx);
    });
    click_s3(&ui, cx, "s3-save");
    ui.update(cx, |w, cx| w.input("Family", cx));
    click_s3(&ui, cx, "location-save");
    let original = fs::read(&file).unwrap();
    ui.update(cx, |w, cx| w.input("2026/", cx));
    click_s3(&ui, cx, "s3-save");
    click_s3(&ui, cx, "location-save");
    ui.update(cx, |w, cx| {
        assert!(
            ui.view
                .read(cx)
                .locations
                .dialog
                .as_ref()
                .unwrap()
                .error
                .is_some()
        );
        w.input("Family", cx);
    });
    click_s3(&ui, cx, "location-save");
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        assert!(
            ui.view
                .read(cx)
                .locations
                .dialog
                .as_ref()
                .unwrap()
                .error
                .is_none()
        );
        assert_eq!(w.find_all_by_label("Replace").len(), 1);
        w.input("2", cx);
    });
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        assert!(w.find_all_by_label("Replace").is_empty());
        assert!(
            ui.view
                .read(cx)
                .locations
                .dialog
                .as_ref()
                .unwrap()
                .confirm
                .is_none()
        );
        w.press("backspace", cx);
    });
    click_s3(&ui, cx, "location-save");
    assert_eq!(fs::read(&file).unwrap(), original);
}

fn start_aws_setup(
    ui: &Fixture,
    cx: &mut TestAppContext,
    origin: &crate::test_support::fixture::Server,
    bucket: &str,
    region: &'static str,
) {
    ui.update(cx, |w, cx| {
        ui.view.update(cx, |view, _| {
            install_s3_client(view, crate::test_support::setup_client(origin, region));
        });
        w.press("cmd-shift-o", cx);
        w.input(&format!("s3://{bucket}/archives/"), cx);
        let profile = ui.view.read(cx).s3_profile.clone();
        profile.update(cx, |input, cx| input.set_value("backup", w, cx));
    });
    click_s3(ui, cx, "s3-setup");
}

#[gpui_kit::test]
fn aws_setup_checks_then_saves_and_browses_without_writes(cx: &mut TestAppContext) {
    let origin = crate::test_support::fixture::Server::start();
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("locations.json");
    let ui = Fixture::new_sized(cx, 680., 480.);
    start_aws_setup(&ui, cx, &origin, "setup-existing", "eu-west-1");
    assert!(origin.trace().is_empty());
    click_s3(&ui, cx, "setup-check");
    ui.update(cx, |w, cx| {
        ui.view
            .update(cx, |view, _| view.locations.file = Some(file.clone()));
        w.render_frame(cx);
        let panel = ui.view.read(cx).s3_open.as_ref().unwrap();
        let Some(super::setup::Wizard::Review(review)) = &panel.setup else {
            panic!("{:?}", panel.error)
        };
        assert!(review.pending.is_none());
        assert_eq!(review.location.identity.account, "123456789012");
        assert_eq!(review.permissions, ["s3:ListBucket"]);
        assert_eq!(review.address.region.as_deref(), Some("eu-west-1"));
        assert!(w.find_all_by_label("Create Bucket").is_empty());
    });
    assert!(!file.exists());
    click_s3(&ui, cx, "setup-save");
    ui.update(cx, |w, cx| w.input("Daily", cx));
    click_s3(&ui, cx, "location-save");
    let saved = fs::read_to_string(&file).unwrap();
    assert!(
        saved.contains("eu-west-1")
            && saved.contains("backup")
            && saved.contains("s3://setup-existing/archives/")
    );
    assert!(!saved.contains("123456789012") && !saved.contains("fixtureOnlySecret"));
    click_s3(&ui, cx, "setup-browse");
    ui.update(cx, |_, cx| {
        let panel = ui.view.read(cx).s3_open.as_ref().unwrap();
        assert!(panel.setup.is_none());
        assert_eq!(
            panel.folder.as_ref().unwrap().page.objects[0].key,
            "archives/photos.ggi"
        );
    });
    let trace = origin.trace();
    assert_eq!(
        trace.iter().map(|r| r.method.as_str()).collect::<Vec<_>>(),
        ["POST", "GET", "HEAD", "GET"]
    );
}

#[gpui_kit::test]
fn aws_setup_requires_a_fresh_exact_confirmation_and_creates_once(cx: &mut TestAppContext) {
    let origin = crate::test_support::fixture::Server::start();
    let ui = Fixture::new(cx);
    start_aws_setup(&ui, cx, &origin, "setup-new", "eu-west-1");
    click_s3(&ui, cx, "setup-check");
    ui.update(cx, |_, cx| {
        assert!(
            ui.view
                .read(cx)
                .s3_open
                .as_ref()
                .unwrap()
                .error
                .as_ref()
                .unwrap()
                .contains("not found")
        );
    });
    click_s3(&ui, cx, "setup-new");
    click_s3(&ui, cx, "setup-check");
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        let panel = ui.view.read(cx).s3_open.as_ref().unwrap();
        let Some(super::setup::Wizard::Review(review)) = &panel.setup else {
            panic!("{:?}", panel.error)
        };
        assert!(review.pending.is_some());
        assert!(review.permissions.contains(&"s3:CreateBucket"));
        w.input("setup-new ", cx);
        w.press("enter", cx);
        ui.view.update(cx, |view, cx| view.create_bucket(w, cx));
        assert!(ui.view.read(cx).busy.is_none());
    });
    click_s3(&ui, cx, "setup-back");
    click_s3(&ui, cx, "setup-check");
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        assert!(
            ui.view
                .read(cx)
                .setup_confirmation
                .read(cx)
                .value()
                .is_empty()
        );
        w.input("setup-new", cx);
        w.press("enter", cx);
        assert!(ui.view.read(cx).busy.is_none());
        // Tab past Back and Cancel to Create Bucket. Enter must not send a write.
        for _ in 0..3 {
            w.focus_next(cx);
        }
        w.press("enter", cx);
        assert!(ui.view.read(cx).busy.is_none());
        // Applying must retain the reviewed SDK client.
        ui.view.update(cx, |view, _| {
            view.s3_client_factory = Some(Arc::new(|_| panic!("rebuilt reviewed client")))
        });
    });
    let before = origin.trace().len();
    assert!(origin.trace().iter().all(|r| r.method != "PUT"));
    click_s3(&ui, cx, "setup-create");
    ui.update(cx, |w, cx| {
        let panel = ui.view.read(cx).s3_open.as_ref().unwrap();
        let Some(super::setup::Wizard::Review(review)) = &panel.setup else {
            panic!("{:?}", panel.error)
        };
        assert!(review.pending.is_none());
        ui.view.update(cx, |view, cx| view.create_bucket(w, cx));
    });
    let trace = origin.trace();
    assert_eq!(
        trace[before..]
            .iter()
            .map(|r| r.method.as_str())
            .collect::<Vec<_>>(),
        ["POST", "GET", "PUT"]
    );
}

#[gpui_kit::test]
fn aws_setup_rejects_stale_identity_and_does_not_retry_lost_creation(cx: &mut TestAppContext) {
    for bucket in [
        "setup-changed-role",
        "setup-race",
        "setup-region-race",
        "setup-lost",
    ] {
        let origin = crate::test_support::fixture::Server::start();
        let ui = Fixture::new(cx);
        start_aws_setup(&ui, cx, &origin, bucket, "eu-west-1");
        click_s3(&ui, cx, "setup-new");
        click_s3(&ui, cx, "setup-check");
        ui.update(cx, |w, cx| {
            w.render_frame(cx);
            w.input(bucket, cx);
        });
        click_s3(&ui, cx, "setup-create");
        ui.update(cx, |w, cx| {
            let panel = ui.view.read(cx).s3_open.as_ref().unwrap();
            assert!(matches!(
                panel.setup,
                Some(super::setup::Wizard::Form(
                    gaga_app::s3::SetupAction::UseExisting
                ))
            ));
            let error = panel.error.as_ref().unwrap();
            match bucket {
                "setup-lost" => assert!(error.contains("Could not confirm"), "{error}"),
                "setup-region-race" => {
                    assert!(
                        error.contains("Could not confirm")
                            && error.contains("Check your AWS region"),
                        "{error}"
                    );
                    assert!(!error.contains("Unavailable"), "{error}");
                }
                _ => assert!(error.contains("changed"), "{error}"),
            }
            ui.view.update(cx, |view, cx| view.create_bucket(w, cx));
        });
        assert_eq!(
            origin.trace().iter().filter(|r| r.method == "PUT").count(),
            usize::from(bucket == "setup-lost")
        );
    }
}

#[gpui_kit::test]
fn aws_setup_refuses_unsafe_plans_and_allows_cancellation(cx: &mut TestAppContext) {
    for (bucket, region, expected) in [
        ("setup-forbidden", "eu-west-1", "denied"),
        ("setup-ambiguous", "eu-west-1", "unavailable"),
        ("setup-wrong-region", "eu-west-1", "region"),
        ("setup-new", "us-east-1", "manually"),
        ("setup-reserved-an", "eu-west-1", "reserved"),
    ] {
        let origin = crate::test_support::fixture::Server::start();
        let ui = Fixture::new(cx);
        start_aws_setup(&ui, cx, &origin, bucket, region);
        click_s3(&ui, cx, "setup-new");
        click_s3(&ui, cx, "setup-check");
        ui.update(cx, |_, cx| {
            let panel = ui.view.read(cx).s3_open.as_ref().unwrap();
            let error = panel.error.as_ref().unwrap();
            assert!(error.contains(expected), "{bucket}: {error}");
            assert!(matches!(panel.setup, Some(super::setup::Wizard::Form(_))));
        });
        assert!(origin.trace().iter().all(|r| r.method != "PUT"));
    }
    let origin = crate::test_support::fixture::Server::start();
    let ui = Fixture::new(cx);
    start_aws_setup(&ui, cx, &origin, "setup-existing", "eu-west-1");
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        w.click("setup-check", cx);
        w.press("escape", cx);
    });
    ui.update(cx, |_, cx| {
        assert!(
            ui.view
                .read(cx)
                .s3_open
                .as_ref()
                .unwrap()
                .error
                .as_ref()
                .unwrap()
                .contains("cancelled")
        );
    });
    assert!(origin.trace().is_empty());
}

#[gpui_kit::test]
fn aws_setup_checks_only_valid_bucket_prefixes(cx: &mut TestAppContext) {
    let ui = Fixture::new(cx);
    ui.update(cx, |w, cx| {
        ui.view.update(cx, |view, cx| {
            view.s3_client_factory = Some(Arc::new(|_| panic!("invalid input reached AWS")));
            view.open_setup(w, cx);
        });
    });
    for uri in [
        "",
        "https://photos/",
        "s3://photos/file.ggi",
        "s3://photos/file.gga",
        "s3://photos/.gaga/jobs/",
        "s3://photos/album",
    ] {
        ui.update(cx, |w, cx| {
            let field = ui.view.read(cx).s3_uri.clone();
            field.update(cx, |input, cx| input.set_value(uri, w, cx));
            w.press("enter", cx);
        });
        ui.update(cx, |_, cx| {
            let view = ui.view.read(cx);
            assert!(view.busy.is_none());
            let error = view.s3_open.as_ref().unwrap().error.as_deref().unwrap();
            assert!(
                !error.contains(".gga") && !error.contains(".ggi"),
                "{uri}: {error}"
            );
            assert!(
                error.contains("bucket") || error.contains("folder"),
                "{uri}: {error}"
            );
        });
    }
    ui.update(cx, |w, cx| {
        w.press("escape", cx);
        assert!(ui.view.read(cx).s3_open.as_ref().unwrap().setup.is_none());
        w.press("escape", cx);
        assert!(ui.view.read(cx).s3_open.is_none());
    });
}

#[gpui_kit::test]
fn aws_setup_enter_activates_focused_buttons_without_submitting_the_form(cx: &mut TestAppContext) {
    let origin = crate::test_support::fixture::Server::start();
    let ui = Fixture::new(cx);
    start_aws_setup(&ui, cx, &origin, "setup-existing", "eu-west-1");
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        // New bucket is immediately before the URI field in the tab order.
        w.focus_prev(cx);
        w.press("enter", cx);
        let view = ui.view.read(cx);
        assert!(view.busy.is_none());
        assert!(matches!(
            view.s3_open.as_ref().unwrap().setup,
            Some(super::setup::Wizard::Form(
                gaga_app::s3::SetupAction::CreateBucket
            ))
        ));
    });
    assert!(origin.trace().is_empty());
    click_s3(&ui, cx, "setup-existing");
    ui.update(cx, |w, cx| w.press("enter", cx));
    ui.update(cx, |w, cx| {
        w.render_frame(cx);
        // Browse is the last tab stop on the read-only result screen.
        w.focus_prev(cx);
        w.press("enter", cx);
    });
    ui.update(cx, |_, cx| {
        assert!(ui.view.read(cx).s3_open.as_ref().unwrap().folder.is_some());
    });
    assert!(origin.trace().iter().all(|r| r.method != "PUT"));
}
