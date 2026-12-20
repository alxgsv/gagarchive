//! Menu items and keyboard shortcuts share the same view actions.
use super::{Desktop, Request};
use gpui_kit::{component::input, prelude::FluentBuilder as _, *};

gpui_kit::actions!(
    gagarchive,
    [
        OpenArchive,
        OpenS3,
        SetupAws,
        NewArchive,
        UploadArchive,
        OpenJobs,
        FindPath,
        ToggleInspector,
        ExtractSelection,
        CloseWindow,
        Minimize,
        Zoom,
        FullScreen,
        Hide,
        HideOthers,
        ShowAll,
        Quit
    ]
);

fn binding(cx: &App, keystrokes: &str, action: impl Action + 'static) -> KeyBinding {
    KeyBinding::load(keystrokes, Box::new(action), None, false, None, cx)
        .unwrap_or_else(|error| panic!("invalid key binding {keystrokes:?}: {error}"))
}

pub fn init(cx: &mut App) {
    cx.bind_keys([
        binding(cx, "secondary-n", NewArchive),
        binding(cx, "secondary-u", UploadArchive),
        binding(cx, "secondary-o", OpenArchive),
        binding(cx, "secondary-shift-o", OpenS3),
        binding(cx, "secondary-j", OpenJobs),
        binding(cx, "secondary-f", FindPath),
        binding(cx, "secondary-i", ToggleInspector),
        binding(cx, "secondary-shift-e", ExtractSelection),
        binding(cx, "secondary-w", CloseWindow),
    ]);
    #[cfg(target_os = "macos")]
    cx.bind_keys([
        binding(cx, "cmd-m", Minimize),
        binding(cx, "ctrl-cmd-f", FullScreen),
        binding(cx, "cmd-h", Hide),
        binding(cx, "alt-cmd-h", HideOthers),
        binding(cx, "cmd-q", Quit),
    ]);
    if !cfg!(target_os = "macos") {
        return;
    }
    cx.on_action(|_: &Hide, cx| cx.hide())
        .on_action(|_: &HideOthers, cx| cx.hide_other_apps())
        .on_action(|_: &ShowAll, cx| cx.unhide_other_apps())
        .on_action(|_: &Quit, cx| cx.quit());
    cx.set_menus([
        Menu::new("Gagarchive").items([
            MenuItem::os_submenu("Services", SystemMenuType::Services),
            MenuItem::separator(),
            MenuItem::action("Hide Gagarchive", Hide),
            MenuItem::action("Hide Others", HideOthers),
            MenuItem::action("Show All", ShowAll),
            MenuItem::separator(),
            MenuItem::action("Quit Gagarchive", Quit),
        ]),
        Menu::new("File").items([
            MenuItem::action("New Archive…", NewArchive),
            MenuItem::action("Upload Archive to S3…", UploadArchive),
            MenuItem::action("Open…", OpenArchive),
            MenuItem::action("Open S3 Location…", OpenS3),
            MenuItem::action("Set Up AWS…", SetupAws),
            MenuItem::action("Jobs…", OpenJobs),
            MenuItem::action("Extract Selection…", ExtractSelection),
            MenuItem::separator(),
            MenuItem::action("Close Window", CloseWindow),
        ]),
        Menu::new("Edit").items([
            MenuItem::os_action("Undo", input::Undo, OsAction::Undo),
            MenuItem::os_action("Redo", input::Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action("Cut", input::Cut, OsAction::Cut),
            MenuItem::os_action("Copy", input::Copy, OsAction::Copy),
            MenuItem::os_action("Paste", input::Paste, OsAction::Paste),
            MenuItem::os_action("Select All", input::SelectAll, OsAction::SelectAll),
            MenuItem::separator(),
            MenuItem::action("Find…", FindPath),
        ]),
        Menu::new("View").items([
            MenuItem::action("Toggle Inspector", ToggleInspector),
            MenuItem::separator(),
            MenuItem::action("Toggle Full Screen", FullScreen),
        ]),
        Menu::new("Window").items([
            MenuItem::action("Minimize", Minimize),
            MenuItem::action("Zoom", Zoom),
        ]),
    ]);
}

impl Desktop {
    pub fn actions(&self, root: Stateful<Div>, cx: &Context<Self>) -> Stateful<Div> {
        let idle = !self.is_locked();
        root.on_action(|_: &CloseWindow, w, _| w.remove_window())
            .on_action(|_: &Minimize, w, _| w.minimize_window())
            .on_action(|_: &Zoom, w, _| w.zoom_window())
            .on_action(|_: &FullScreen, w, _| w.toggle_fullscreen())
            .when(idle, |root| {
                root.on_action(
                    cx.listener(|this, _: &OpenArchive, w, cx| this.choose(Request::Open, w, cx)),
                )
                .on_action(cx.listener(|this, _: &OpenS3, w, cx| {
                    this.open_s3_panel(w, cx);
                }))
                .on_action(cx.listener(|this, _: &SetupAws, w, cx| this.open_setup(w, cx)))
                .on_action(cx.listener(|this, _: &NewArchive, w, cx| this.new_archive(w, cx)))
                .on_action(cx.listener(|this, _: &UploadArchive, w, cx| this.upload_archive(w, cx)))
                .on_action(cx.listener(|this, _: &OpenJobs, window, cx| this.open_jobs(window, cx)))
            })
            .when(idle && self.browser.is_some(), |root| {
                root.on_action(cx.listener(|this, _: &FindPath, w, cx| this.find(w, cx)))
                    .on_action(
                        cx.listener(|this, _: &ToggleInspector, _, cx| this.toggle_inspector(cx)),
                    )
                    .on_action(cx.listener(|this, _: &input::SelectAll, window, cx| {
                        if this.focus.is_focused(window) {
                            this.select_all_page(window, cx);
                        } else {
                            cx.propagate();
                        }
                    }))
            })
            .when(idle && self.can_extract(), |root| {
                root.on_action(cx.listener(|this, _: &ExtractSelection, w, cx| this.extract(w, cx)))
            })
    }
}
