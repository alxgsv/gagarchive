mod locations;
mod restore;
mod setup;
mod style;
use super::{
    Busy, Compression, CreateOptions, Desktop, JobAction, JobsView, Pairing, Request, Row,
};
use gaga_app::{
    JobPhase, PackJobStatus,
    s3::{ArchiveClass, JobStatus as UploadJobStatus},
};
use gpui_kit::{
    assets::IconName,
    base::Selectable as _,
    component::{
        ActiveTheme as _, Disableable as _, Icon, Placement, Sizable as _, Theme, TitleBar,
        button::{Button, ButtonCustomVariant, ButtonVariants as _},
        h_flex,
        input::Input,
        progress::Progress,
        scroll::ScrollableElement as _,
        switch::Switch,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use std::{
    ops::Range,
    sync::{Arc, LazyLock},
};
use style::*;
pub use style::{init_theme, set_appearance};

/// The frame around the sheet: title bar height, sidebar widths, and the
/// window width below which the sidebar folds to icons. The folded sidebar
/// still clears the macOS window buttons.
const TITLE_HEIGHT: f32 = 46.;
const SIDEBAR_WIDTH: f32 = 208.;
const RAIL_WIDTH: f32 = 76.;
const RAIL_BELOW: f32 = 860.;
const SHEET_MARGIN: f32 = 8.;

/// The spacing of an entry row, which its checkbox also covers.
const ROW_PADDING: f32 = 10.;
const ROW_GAP: f32 = 8.;

static MARK: LazyLock<Arc<Image>> = LazyLock::new(|| {
    Arc::new(Image::from_bytes(
        ImageFormat::Png,
        include_bytes!("../icons/icon.png").to_vec(),
    ))
});

static LAKE: LazyLock<Arc<Image>> = LazyLock::new(|| {
    Arc::new(Image::from_bytes(
        ImageFormat::Svg,
        include_bytes!("../icons/lake.svg").to_vec(),
    ))
});

pub(super) fn job_controls(
    job: &PackJobStatus,
    resuming: bool,
    pending: bool,
) -> (bool, bool, bool) {
    let can_pause =
        job.running && job.phase == JobPhase::Writing && !job.pause_requested && !pending;
    let can_resume = !job.running
        && !resuming
        && !pending
        && matches!(
            job.phase,
            JobPhase::Writing | JobPhase::Publishing | JobPhase::Cleanup
        );
    let can_cancel = !job.running
        && !resuming
        && !pending
        && matches!(
            job.phase,
            JobPhase::Writing | JobPhase::Publishing | JobPhase::Cancelling
        );
    (can_pause, can_resume, can_cancel)
}

fn s3_pause_phase(phase: JobPhase) -> bool {
    matches!(
        phase,
        JobPhase::Writing | JobPhase::Staging | JobPhase::Completing | JobPhase::Publishing
    )
}

pub(super) fn s3_job_controls(
    job: &UploadJobStatus,
    resuming: bool,
    pending: bool,
) -> (bool, bool, bool) {
    let can_pause = job.running && s3_pause_phase(job.phase) && !job.pause_requested && !pending;
    let can_resume = !job.running
        && !resuming
        && !pending
        && matches!(
            job.phase,
            JobPhase::Writing
                | JobPhase::Staging
                | JobPhase::Completing
                | JobPhase::Publishing
                | JobPhase::Cleanup
        );
    let can_cancel = !job.running
        && !resuming
        && !pending
        && matches!(
            job.phase,
            JobPhase::Writing | JobPhase::Staging | JobPhase::Cancelling
        );
    (can_pause, can_resume, can_cancel)
}

pub(super) fn archive_class_label(class: ArchiveClass) -> &'static str {
    match class {
        ArchiveClass::DeepArchive => "Glacier Deep Archive",
        ArchiveClass::Standard => "Standard",
    }
}

pub(super) fn s3_job_kind(job: &UploadJobStatus) -> &'static str {
    if job.direct_pack { "s3-pack" } else { "upload" }
}

pub(super) fn s3_job_status(job: &UploadJobStatus, resuming: bool) -> &'static str {
    if resuming && !job.running {
        "starting"
    } else if job.running {
        "running"
    } else if job.pause_requested && s3_pause_phase(job.phase) {
        "paused"
    } else {
        "idle"
    }
}

pub(super) fn s3_job_progress(job: &UploadJobStatus) -> String {
    let confirmed = bytes(job.confirmed_bytes);
    let archive = bytes(job.archive_bytes);
    if job.archive_bytes_estimated {
        format!("{confirmed} confirmed · estimated archive ≤ {archive}")
    } else {
        format!("{confirmed} confirmed · archive {archive}")
    }
}

fn s3_aws_hint(job: &UploadJobStatus) -> String {
    match (&job.aws.profile, &job.aws.region) {
        (Some(profile), Some(region)) => format!("profile {profile} · region {region}"),
        (Some(profile), None) => format!("profile {profile}"),
        (None, Some(region)) => format!("region {region}"),
        (None, None) => "AWS environment defaults".into(),
    }
}

pub(super) fn bytes(value: u64) -> String {
    let mut size = value as f64;
    for unit in ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"] {
        if size < 1024. {
            return if unit == "B" {
                format!("{value} B")
            } else {
                format!("{size:.1} {unit}")
            };
        }
        size /= 1024.;
    }
    unreachable!()
}

/// The directory part of a path, up to and including its last slash.
fn parent_range(path: &str) -> Range<usize> {
    0..path.rfind('/').map_or(0, |slash| slash + 1)
}

fn danger_button(id: String, label: &'static str, cx: &App) -> Button {
    let danger = cx.theme().danger;
    button(id, label).custom(
        ButtonCustomVariant::new(cx)
            .color(cx.theme().transparent)
            .foreground(danger)
            .hover(danger.opacity(0.12))
            .active(danger.opacity(0.2)),
    )
}

/// Capitalizes a job phase or kind shared with the command line.
fn sentence(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

fn percent(done: f64, total: f64) -> f32 {
    if total > 0. {
        (done / total * 100.).clamp(0., 100.) as f32
    } else {
        0.
    }
}

/// A job from either store, ready to draw.
struct JobRow {
    id: String,
    icon: IconName,
    name: String,
    detail: String,
    phase: &'static str,
    status: &'static str,
    progress: String,
    done: f32,
    running: bool,
    pausing: bool,
    controls: (bool, bool, bool),
}

impl Desktop {
    fn file_icon(&self, row: &Row, size: f32, tint: Hsla) -> AnyElement {
        let directory = row.directory;
        let fallback = move || {
            let icon = if directory {
                IconName::Folder
            } else {
                IconName::FileText
            };
            Icon::new(icon)
                .with_size(px(size))
                .text_color(tint)
                .into_any_element()
        };
        #[cfg(target_os = "macos")]
        if let Some(image) = self.icons.borrow_mut().get(row) {
            return img(image)
                .size(px(size))
                .flex_shrink_0()
                .with_fallback(fallback)
                .into_any_element();
        }
        fallback()
    }

    /// The checkbox of a row. The icon alone is a small target, so the clickable
    /// area also covers the row's leading padding and the gap after the icon.
    fn checkbox(&self, index: usize, row: &Row, cx: &Context<Self>) -> impl IntoElement {
        let (icon, tint) = if self.checked.contains(&row.id) {
            (IconName::SquareCheck, cx.theme().ring)
        } else {
            (IconName::Square, dim(cx))
        };
        h_flex()
            .id(("entry-check", row.id))
            .h_full()
            .flex_shrink_0()
            .ml(px(-ROW_PADDING))
            .mr(px(-ROW_GAP))
            .pl(px(ROW_PADDING))
            .pr(px(ROW_GAP))
            .child(Icon::new(icon).with_size(px(14.)).text_color(tint))
            // Without the press, the row sees no click, which would clear the other
            // checks, even when the button is released outside the checkbox.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                this.click_check(index, event.modifiers(), window, cx);
            }))
            .test_support()
    }

    /// A sidebar action. The folded sidebar shows the icon and moves the name
    /// to a tooltip.
    fn nav(
        &self,
        id: &'static str,
        icon: IconName,
        label: &'static str,
        keys: &'static str,
        rail: bool,
        cx: &App,
    ) -> Button {
        let locked = self.is_locked();
        let button = Button::new(id)
            .ghost()
            .small()
            .rounded(px(7.))
            .disabled(locked);
        if rail {
            return button
                .size(px(32.))
                .icon(icon)
                .tooltip(label)
                .tooltip_placement(Placement::Right);
        }
        let fade = if locked { 0.5 } else { 1. };
        let (tint, hint) = (
            cx.theme().muted_foreground.opacity(fade),
            dim(cx).opacity(fade),
        );
        button
            .w_full()
            .h(px(30.))
            .px(px(8.))
            .accessibility_label(label)
            .child(
                h_flex()
                    .w_full()
                    .gap(px(9.))
                    .child(Icon::new(icon).with_size(px(15.)).text_color(tint))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.))
                            .child(label),
                    )
                    .when(cfg!(target_os = "macos"), |row| {
                        row.child(div().text_size(px(11.)).text_color(hint).child(keys))
                    }),
            )
    }

    fn sidebar(&self, rail: bool, cx: &Context<Self>) -> impl IntoElement {
        let section = |title: &'static str| {
            if rail {
                div()
                    .w(px(20.))
                    .h(px(1.))
                    .my(px(8.))
                    .bg(cx.theme().border)
                    .into_any_element()
            } else {
                heading(title, cx)
                    .px(px(8.))
                    .pt(px(16.))
                    .pb(px(4.))
                    .text_size(px(11.5))
                    .into_any_element()
            }
        };
        v_flex()
            .id("sidebar")
            .w(px(if rail { RAIL_WIDTH } else { SIDEBAR_WIDTH }))
            .flex_shrink_0()
            .h_full()
            .px(px(8.))
            .pb(px(SHEET_MARGIN))
            .when(rail, |bar| bar.items_center())
            .child(
                self.nav("open", IconName::FolderOpen, "Open File…", "⌘O", rail, cx)
                    .on_click(
                        cx.listener(|this, _, window, cx| this.choose(Request::Open, window, cx)),
                    ),
            )
            .child(
                self.nav(
                    "new-archive",
                    IconName::Archive,
                    "New Archive…",
                    "⌘N",
                    rail,
                    cx,
                )
                .on_click(cx.listener(|this, _, window, cx| this.new_archive(window, cx))),
            )
            .child(section("Amazon S3"))
            .child(
                self.nav("open-s3", IconName::Cloud, "Open S3…", "⇧⌘O", rail, cx)
                    .on_click(cx.listener(|this, _, window, cx| this.open_s3_panel(window, cx))),
            )
            .child(
                self.nav(
                    "upload-archive",
                    IconName::CloudUpload,
                    "Upload Archive…",
                    "⌘U",
                    rail,
                    cx,
                )
                .on_click(cx.listener(|this, _, window, cx| this.upload_archive(window, cx))),
            )
            .child(
                self.nav("setup-aws", IconName::KeyRound, "Set Up AWS…", "", rail, cx)
                    .on_click(cx.listener(|this, _, window, cx| this.open_setup(window, cx))),
            )
            .child(section("Activity"))
            .child(
                self.nav("jobs", IconName::ListTodo, "Jobs…", "⌘J", rail, cx)
                    .on_click(cx.listener(|this, _, window, cx| this.open_jobs(window, cx))),
            )
            .when(!self.restores.bookmarks.is_empty(), |bar| {
                bar.child(div().flex_1())
                    .child(self.restore_summary(rail, cx))
            })
    }

    fn toolbar(&self, rail: bool, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let frame = if rail { RAIL_WIDTH } else { SIDEBAR_WIDTH };
        let inset = if cfg!(target_os = "macos") && !window.is_fullscreen() {
            frame.max(84.)
        } else {
            frame
        };
        let bar = TitleBar::new()
            .h(px(TITLE_HEIGHT))
            .pl(px(inset + 6.))
            .pr(px(SHEET_MARGIN))
            .bg(theme.title_bar)
            .border_b_0();
        let Some(browser) = &self.browser else {
            return bar;
        };
        let (pairing, tone) = match browser.report.pairing {
            Pairing::Embedded => ("Embedded index", theme.muted_foreground),
            Pairing::Matched => ("Matched index", theme.muted_foreground),
            Pairing::Unchecked => ("Index only", theme.warning),
        };
        bar.child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap(px(8.))
                .pr_3()
                .child(img(MARK.clone()).size(px(20.)).flex_shrink_0())
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_ellipsis_middle()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_size(px(13.5))
                        .child(browser.name.clone()),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(12.))
                        .text_color(theme.muted_foreground)
                        .child(bytes(browser.report.info.archive_size)),
                )
                .child(pill(pairing, tone)),
        )
        .child(
            h_flex()
                .flex_shrink_0()
                .gap(px(6.))
                .child(
                    div().w(px(212.)).child(
                        Input::new(&self.filter)
                            .id("filter")
                            .aria_label("Search paths")
                            .small()
                            .h(px(28.))
                            .text_size(px(13.))
                            .rounded(px(7.))
                            .cleanable(true)
                            .disabled(self.is_locked())
                            .prefix(
                                Icon::new(IconName::Search)
                                    .small()
                                    .text_color(theme.muted_foreground),
                            ),
                    ),
                )
                .child(
                    icon_button(
                        "toggle-inspector",
                        IconName::PanelRight,
                        if self.inspector {
                            "Hide Inspector"
                        } else {
                            "Show Inspector"
                        },
                    )
                    .selected(self.inspector)
                    .when(self.inspector, |button| button.bg(theme.list_active))
                    .disabled(self.is_locked())
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_inspector(cx))),
                ),
        )
    }

    fn welcome(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let accent = theme.ring;
        let locked = self.is_locked();
        div().flex_1().min_h_0().p(px(14.)).child(
            v_flex()
                .id("welcome")
                .size_full()
                .items_center()
                .justify_center()
                .rounded(px(8.))
                .border_1()
                .border_dashed()
                .border_color(theme.input)
                .drag_over::<ExternalPaths>(move |style, _, _, _| {
                    style.border_color(accent).bg(accent.opacity(0.08))
                })
                .child(img(MARK.clone()).size(px(76.)))
                .child(
                    div()
                        .mt(px(14.))
                        .text_size(px(19.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Gagarchive"),
                )
                .child(
                    div()
                        .mt(px(4.))
                        .text_color(theme.muted_foreground)
                        .child("Drop an archive, index, or folder here."),
                )
                .child(
                    h_flex()
                        .mt(px(18.))
                        .gap(px(8.))
                        .child(
                            button("welcome-open", "Open File…")
                                .primary()
                                .disabled(locked)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.choose(Request::Open, window, cx)
                                })),
                        )
                        .child(
                            button("welcome-new", "New Archive…")
                                .disabled(locked)
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.new_archive(window, cx)),
                                ),
                        ),
                ),
        )
    }

    fn entries(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let page = &self.page;
        let theme = cx.theme();
        let focused = self.focus.is_focused(window) && window.is_window_active();
        let rows = v_flex()
            .id("rows")
            .role(Role::ListBox)
            .aria_label("Archive contents")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .px(px(8.))
            .py(px(6.))
            .when(page.rows.is_empty(), |list| {
                let empty = self.browser.as_ref().is_some_and(|b| b.is_empty());
                list.child(
                    v_flex()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .gap_3()
                        .text_color(theme.muted_foreground)
                        .when(empty, |panel| {
                            panel.child(img(LAKE.clone()).w(px(210.)).h(px(112.)))
                        })
                        .child(if empty {
                            "This archive is empty."
                        } else {
                            "No matching paths"
                        }),
                )
            })
            .children(page.rows.iter().enumerate().map(|(index, row)| {
                let single = self.checked.is_empty();
                let cursor = index == self.selected;
                let checked = self.checked.contains(&row.id);
                let is_selected = if single { cursor } else { checked };
                let size = if row.directory {
                    "—".into()
                } else {
                    bytes(row.original)
                };
                let path = StyledText::new(row.path.clone()).with_highlights([(
                    parent_range(&row.path),
                    HighlightStyle {
                        color: Some(theme.muted_foreground),
                        ..Default::default()
                    },
                )]);
                h_flex()
                    .id(("entry", row.id))
                    .role(Role::ListBoxOption)
                    .aria_selected(is_selected)
                    .aria_label(row.path.clone())
                    .relative()
                    .h(px(28.))
                    .flex_shrink_0()
                    .px(px(ROW_PADDING))
                    .gap(px(ROW_GAP))
                    .rounded(px(7.))
                    .map(|r| {
                        if checked {
                            r.bg(theme.ring.opacity(0.16))
                        } else if cursor {
                            r.bg(theme.list_active)
                        } else {
                            r.hover(|style| style.bg(theme.list_hover))
                        }
                    })
                    // The keyboard cursor, shown while the list has focus.
                    .when(cursor && focused, |r| {
                        r.child(
                            div()
                                .absolute()
                                .left_0()
                                .top(px(6.))
                                .w(px(2.))
                                .h(px(16.))
                                .rounded(px(1.))
                                .bg(theme.ring),
                        )
                    })
                    .child(self.checkbox(index, row, cx))
                    .child(self.file_icon(row, 18., theme.muted_foreground))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_ellipsis_middle()
                            .child(path),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_color(theme.muted_foreground)
                            .text_size(px(12.))
                            .child(size),
                    )
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.click_select(index, event.modifiers(), window, cx);
                    }))
                    .test_support()
            }))
            .vertical_scrollbar(&self.scroll);
        v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(
                h_flex()
                    .h(px(32.))
                    .flex_shrink_0()
                    .px(px(18.))
                    .text_size(px(11.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.muted_foreground)
                    .border_b_1()
                    .border_color(theme.border)
                    .child(div().flex_1().child("Path"))
                    .child(div().child("Size")),
            )
            .child(rows)
            .child(self.footer(cx))
    }

    fn footer(&self, cx: &Context<Self>) -> impl IntoElement {
        let page = &self.page;
        let end = page.offset + page.rows.len();
        let paginated = page.offset != 0 || end < page.total;
        let noun = if page.total == 1 { "item" } else { "items" };
        let label = if paginated {
            format!("{}–{end} of {} {noun}", page.offset + 1, page.total)
        } else {
            format!("{} {noun}", page.total)
        };
        let locked = self.is_locked();
        h_flex()
            .min_h(px(40.))
            .flex_shrink_0()
            .flex_wrap()
            .gap(px(6.))
            .px(px(10.))
            .py(px(6.))
            .border_t_1()
            .border_color(cx.theme().border)
            .text_color(cx.theme().muted_foreground)
            .text_size(px(12.))
            .when(paginated, |bar| {
                bar.child(
                    icon_button("previous", IconName::ChevronLeft, "Previous Page")
                        .size(px(26.))
                        .disabled(locked || page.offset == 0)
                        .on_click(cx.listener(|this, _, w, cx| this.turn_page(false, w, cx))),
                )
            })
            .child(div().px(px(8.)).child(label))
            .when(paginated, |bar| {
                bar.child(
                    icon_button("next", IconName::ChevronRight, "Next Page")
                        .size(px(26.))
                        .disabled(locked || end >= page.total)
                        .on_click(cx.listener(|this, _, w, cx| this.turn_page(true, w, cx))),
                )
            })
            .child(div().flex_1())
            .when(self.previous_folder.is_some(), |bar| {
                bar.child(
                    button("back-to-s3", "S3 Folder")
                        .icon(IconName::ChevronLeft)
                        .disabled(locked)
                        .on_click(cx.listener(|this, _, w, cx| this.back_to_folder(w, cx))),
                )
            })
            .when(!self.restored_ids.is_empty(), |bar| {
                bar.child(
                    button("show-all", "Show All Files")
                        .disabled(locked)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.restored_ids.clear();
                            this.load_page(0, cx);
                        })),
                )
            })
            .when(
                self.browser
                    .as_ref()
                    .is_some_and(|browser| browser.local_archive().is_some()),
                |bar| {
                    bar.child(
                        button("upload-current", "Upload to S3…")
                            .disabled(locked)
                            .on_click(cx.listener(|this, _, w, cx| this.upload_current(w, cx))),
                    )
                },
            )
            .when(self.has_detached_index(), |bar| {
                bar.child(
                    button("index-restore", "Restore…")
                        .disabled(locked)
                        .on_click(cx.listener(|this, _, w, cx| this.review_restore(w, cx))),
                )
            })
    }

    fn inspector(&self, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let panel = div()
            .id("inspector")
            .overflow_y_scroll()
            .w(px(248.))
            .flex_shrink_0()
            .border_l_1()
            .border_color(theme.border);
        let value = |label: &'static str, value: String| {
            h_flex()
                .items_start()
                .px(px(12.))
                .py(px(8.))
                .gap(px(10.))
                .text_size(px(12.))
                .line_height(px(16.))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(theme.muted_foreground)
                        .child(label),
                )
                .child(div().flex_1().min_w_0().text_right().child(value))
        };
        let extract = |label: &'static str| {
            button("extract", label)
                .primary()
                .w_full()
                .h(px(30.))
                .disabled(self.is_locked())
                .on_click(cx.listener(|this, _, window, cx| this.extract(window, cx)))
        };
        let checked: Vec<&Row> = self
            .page
            .rows
            .iter()
            .filter(|row| self.checked.contains(&row.id))
            .collect();
        if checked.len() > 1 {
            let detached = self
                .browser
                .as_ref()
                .is_none_or(|browser| browser.report.pairing == Pairing::Unchecked);
            let total = checked
                .iter()
                .fold(0u64, |total, row| total.saturating_add(row.original));
            let folders = checked.iter().filter(|row| row.directory).count();
            let files = checked.len() - folders;
            let help = if detached {
                "Open the matching .gga archive or choose Restore… below the file list."
            } else if folders == 0 {
                "Extracts the selected files. Existing files are kept."
            } else if files == 0 {
                "Extracts the selected folders. Existing files are kept."
            } else {
                "Extracts the selected files and folders. Existing files are kept."
            };
            let mut facts = Vec::new();
            if files > 0 {
                let label = if folders > 0 {
                    "Selected file size"
                } else {
                    "Total size"
                };
                facts.push(value(label, bytes(total)));
                facts.push(value("Files", files.to_string()));
            }
            if folders > 0 {
                facts.push(value("Folders", folders.to_string()));
            }
            return panel.child(
                v_flex()
                    .p(px(14.))
                    .gap(px(12.))
                    .child(
                        div()
                            .px(px(2.))
                            .text_size(px(14.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("{} items selected", checked.len())),
                    )
                    .child(rows(facts, cx))
                    .when(!detached, |p| p.child(extract("Extract Selected…")))
                    .child(caption(help, cx).text_center()),
            );
        }
        let row = if checked.len() == 1 {
            checked.first().copied()
        } else {
            self.page.rows.get(self.selected)
        };
        let Some(row) = row else {
            return panel.child(
                div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_color(theme.muted_foreground)
                    .child("No Selection"),
            );
        };
        let (parent, name) = row
            .path
            .rsplit_once('/')
            .unwrap_or(("Archive root", &row.path));
        let detached = !self.can_extract();
        let help = if detached {
            "Open the matching .gga archive or choose Restore… below the file list."
        } else if row.directory {
            "Includes all contents. Existing files are kept."
        } else {
            "Keeps the original path. Existing files are kept."
        };
        let mut facts = vec![value("Location", parent.to_owned())];
        if !row.directory {
            facts.push(value("Stored size", bytes(row.stored)));
            facts.push(value(
                "Compression",
                if row.compressed { "Zstandard" } else { "None" }.into(),
            ));
        }
        panel.child(
            v_flex()
                .p(px(14.))
                .gap(px(12.))
                .child(
                    v_flex()
                        .items_center()
                        .text_center()
                        .pt(px(10.))
                        .pb(px(4.))
                        .child(self.file_icon(row, 72., theme.muted_foreground))
                        .child(
                            div()
                                .mt(px(10.))
                                .w_full()
                                .text_size(px(14.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(name.to_owned()),
                        )
                        .child(
                            div()
                                .mt(px(2.))
                                .text_size(px(12.))
                                .text_color(theme.muted_foreground)
                                .child(if row.directory {
                                    "Folder".into()
                                } else {
                                    bytes(row.original)
                                }),
                        ),
                )
                .child(rows(facts, cx))
                .when(!detached, |p| {
                    p.child(extract(if row.directory {
                        "Extract Folder…"
                    } else {
                        "Extract File…"
                    }))
                })
                .child(caption(help, cx).text_center()),
        )
    }

    /// The latest message, over the sheet and clear of its footer.
    fn toast(&self, message: &str, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        h_flex()
            .id("notice")
            .role(Role::Status)
            .occlude()
            .absolute()
            .right(px(SHEET_MARGIN + 24.))
            .bottom(px(SHEET_MARGIN + 56.))
            .max_w(px(440.))
            .pl(px(14.))
            .pr(px(10.))
            .py(px(10.))
            .gap(px(12.))
            .rounded(px(10.))
            .shadow_lg()
            .border_1()
            .border_color(theme.input)
            .bg(theme.popover)
            .child(
                div()
                    .size(px(7.))
                    .flex_shrink_0()
                    .rounded_full()
                    .bg(theme.info),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(12.5))
                    .line_height(px(17.))
                    .child(message.to_owned()),
            )
            .child(
                button("dismiss", "Dismiss").on_click(cx.listener(|this, _, _, cx| {
                    this.notice = None;
                    cx.notify();
                })),
            )
    }

    fn compression_button(
        &self,
        id: &'static str,
        label: &'static str,
        value: Compression,
        cx: &Context<Self>,
    ) -> Button {
        let selected = self
            .create_options
            .as_ref()
            .is_some_and(|options| options.compression == value);
        segment(id, label, selected, cx)
            .disabled(self.busy.is_some())
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(options) = &mut this.create_options
                    && options.compression != value
                {
                    options.compression = value;
                    options.s3_estimate = None;
                    options.error = None;
                    cx.notify();
                }
            }))
    }

    fn storage_class_button(
        &self,
        id: &'static str,
        label: &'static str,
        value: ArchiveClass,
        cx: &Context<Self>,
    ) -> Button {
        let selected = self
            .create_options
            .as_ref()
            .is_some_and(|options| options.s3_storage_class == value);
        segment(id, label, selected, cx)
            .disabled(self.busy.is_some())
            .on_click(cx.listener(move |this, _, _, cx| {
                if let Some(options) = &mut this.create_options
                    && options.s3_storage_class != value
                {
                    options.s3_storage_class = value;
                    options.s3_estimate = None;
                    options.error = None;
                    cx.notify();
                }
            }))
    }

    fn creation_s3_fields(
        &self,
        options: &CreateOptions,
        busy: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let hint = if options.is_upload() {
            "Enter a .gga key or keep the filename with s3://my-archive/archives/"
        } else {
            "Example: s3://my-archive/archives/photos.2024.gga"
        };
        v_flex()
            .gap(px(12.))
            .child(
                field(
                    "create-s3-uri",
                    "S3 archive destination",
                    "S3 archive destination",
                    &self.create_s3_uri,
                    busy,
                )
                .child(caption(hint, cx).px(px(2.))),
            )
            .child(
                h_flex()
                    .gap(px(12.))
                    .items_start()
                    .child(
                        field(
                            "create-s3-profile",
                            "AWS profile",
                            "AWS profile",
                            &self.create_s3_profile,
                            busy,
                        )
                        .flex_1(),
                    )
                    .child(
                        field(
                            "create-s3-region",
                            "AWS region",
                            "AWS region",
                            &self.create_s3_region,
                            busy,
                        )
                        .flex_1(),
                    ),
            )
            .child(
                caption(
                    "Leave profile and region blank to use the AWS environment and SDK configuration.",
                    cx,
                )
                .px(px(2.)),
            )
    }

    fn creation_estimate(&self, options: &CreateOptions, cx: &Context<Self>) -> Option<Div> {
        let estimate = options.s3_estimate.as_ref()?;
        let bound = if options.is_upload() { "" } else { "≤ " };
        Some(group(
            "Transfer estimate",
            rows(
                [
                    property(
                        "Archive",
                        format!(
                            "{} ({}, {})",
                            estimate.archive(),
                            archive_class_label(estimate.storage_class),
                            estimate.storage_class.as_str()
                        ),
                        cx,
                    ),
                    property("Index", format!("{} (STANDARD)", estimate.index()), cx),
                    property(
                        if options.is_upload() {
                            "Size"
                        } else {
                            "Encoded size"
                        },
                        format!(
                            "{bound}{} archive · {bound}{} index",
                            bytes(estimate.max_archive_bytes),
                            bytes(estimate.max_index_bytes)
                        ),
                        cx,
                    ),
                    property("Part size", bytes(estimate.part_bytes), cx),
                    property("Local scratch", bytes(estimate.scratch_bytes), cx),
                    property("Stage prefix", estimate.stage_prefix.clone(), cx),
                ],
                cx,
            ),
            cx,
        ))
    }

    fn creation_panel(&self, max_height: Pixels, cx: &Context<Self>) -> AnyElement {
        let Some(options) = &self.create_options else {
            return div().into_any_element();
        };
        let theme = cx.theme();
        let busy = self.busy.is_some();
        let estimating = matches!(self.busy, Some(Busy::Estimating { .. }));
        let estimating_cancelled = matches!(
            &self.busy,
            Some(Busy::Estimating { token }) if token.check().is_err()
        );
        let s3 = options.is_s3();
        let upload = options.is_upload();
        let job_store_available = self.jobs_dir.is_some();
        let source_name = options
            .source
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .unwrap_or("selection")
            .to_owned();
        let source_path = options.source.to_string_lossy().into_owned();
        let action_label = if estimating {
            "Estimating…"
        } else if s3 {
            if options.s3_estimate.is_some() {
                if upload {
                    "Start Upload"
                } else {
                    "Start S3 Creation"
                }
            } else {
                "Review Estimate"
            }
        } else {
            "Choose Destination…"
        };

        let source = h_flex()
            .px(px(12.))
            .py(px(10.))
            .gap(px(10.))
            .child(
                Icon::new(if upload {
                    IconName::Archive
                } else {
                    IconName::Folder
                })
                .with_size(px(18.))
                .text_color(theme.muted_foreground),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_ellipsis_middle()
                            .font_weight(FontWeight::MEDIUM)
                            .child(source_name),
                    )
                    .child(caption(source_path, cx).truncate().text_ellipsis_middle()),
            );

        let destination = |id, label, to_s3: bool| {
            segment(id, label, s3 == to_s3, cx)
                .disabled(busy)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.select_creation_destination(to_s3, window, cx);
                }))
        };
        let mut settings = Vec::new();
        if s3 {
            settings.push(option(
                "Storage class",
                "The sibling .ggi index always uses Standard.",
                segmented(
                    [
                        self.storage_class_button(
                            "storage-deep",
                            "Deep Archive",
                            ArchiveClass::DeepArchive,
                            cx,
                        ),
                        self.storage_class_button(
                            "storage-standard",
                            "Standard",
                            ArchiveClass::Standard,
                            cx,
                        ),
                    ],
                    cx,
                ),
                cx,
            ));
        }
        if !upload {
            settings.push(option(
                "Compression",
                match options.compression {
                    Compression::Auto => "Samples files and compresses only when it saves space.",
                    Compression::Store => "Stores files without compression.",
                    Compression::Zstandard => "Always compresses with Zstandard.",
                },
                segmented(
                    [
                        self.compression_button("compression-auto", "Auto", Compression::Auto, cx),
                        self.compression_button(
                            "compression-store",
                            "Store",
                            Compression::Store,
                            cx,
                        ),
                        self.compression_button(
                            "compression-zstd",
                            "Zstandard",
                            Compression::Zstandard,
                            cx,
                        ),
                    ],
                    cx,
                ),
                cx,
            ));
        }
        if !s3 {
            settings.push(option(
                "External .ggi index",
                if options.external_index {
                    "Creates a sibling .ggi index for browsing the archive while offline."
                } else {
                    "The archive stores an embedded index only."
                },
                Switch::new("external-index")
                    .accessibility_label("External .ggi index")
                    .color(theme.ring)
                    .checked(options.external_index)
                    .disabled(busy)
                    .on_change(cx.listener(|this, _, _, cx| {
                        if let Some(options) = &mut this.create_options {
                            options.external_index = !options.external_index;
                            cx.notify();
                        }
                    })),
                cx,
            ));
        }
        settings.push(option(
            "Resumable",
            if !job_store_available {
                "Unavailable. Set GAGA_JOBS_DIR to use resumable jobs."
            } else if options.resumable {
                if s3 {
                    "Keeps the S3 upload resumable from the shared Jobs panel."
                } else {
                    "Checkpoints each entry in the shared job store so you can pause and resume from Jobs."
                }
            } else if s3 {
                "Runs a one-shot S3 transfer when started."
            } else {
                "Writes the archive in a temporary location and publishes it when finished."
            },
            Switch::new("resumable")
                .accessibility_label("Resumable")
                .color(theme.ring)
                .checked(options.resumable && job_store_available)
                .disabled(busy || !job_store_available)
                .on_change(cx.listener(|this, _, _, cx| {
                    if this.jobs_dir.is_some()
                        && let Some(options) = &mut this.create_options
                    {
                        options.resumable = !options.resumable;
                        options.s3_estimate = None;
                        options.error = None;
                        cx.notify();
                    }
                })),
            cx,
        ));

        let body = v_flex()
            .gap(px(14.))
            .child(
                v_flex()
                    .gap(px(6.))
                    .child(rows(
                        [Some(source), (!upload).then(|| {
                            option(
                                "Destination",
                                if s3 {
                                    "Uploads directly to S3 with a sibling .ggi index."
                                } else {
                                    "Writes an archive file to a local folder."
                                },
                                segmented(
                                    [
                                        destination("destination-local", "Local file", false),
                                        destination("destination-s3", "S3 archive", true),
                                    ],
                                    cx,
                                ),
                                cx,
                            )
                        })]
                        .into_iter()
                        .flatten(),
                        cx,
                    ))
                    .when(upload, |section| {
                        section.child(
                            caption(
                                "Uploads the entire .gga unchanged and publishes a copy of its embedded index.",
                                cx,
                            )
                            .px(px(2.)),
                        )
                    }),
            )
            .when(s3, |body| {
                body.child(self.creation_s3_fields(options, busy, cx))
            })
            .children(self.creation_estimate(options, cx))
            .child(group("Options", rows(settings, cx), cx))
            .child(
                caption(
                    if s3 && options.s3_estimate.is_some() {
                        "Reserve the local scratch space shown above. The archive and sibling .ggi are uploaded directly to S3."
                    } else if s3 {
                        "Reviewing the estimate shows archive, index and local scratch space. No S3 requests are sent."
                    } else {
                        "Packing uses temporary space next to the destination. Keep room for a staging copy."
                    },
                    cx,
                )
                .px(px(2.)),
            );

        let mut dialog = Dialog::new(
            "creation-panel",
            if upload {
                "Upload Archive to S3"
            } else {
                "New Archive"
            },
            500.,
            max_height,
        )
        .error(options.error.clone());
        if s3 {
            dialog = dialog.header(self.saved_button(cx));
        }
        dialog
            .footer(
                button(
                    "create-cancel",
                    if estimating_cancelled {
                        "Cancelling…"
                    } else {
                        "Cancel"
                    },
                )
                .disabled(busy && (!estimating || estimating_cancelled))
                .on_click(cx.listener(|this, _, window, cx| {
                    if matches!(this.busy, Some(Busy::Estimating { .. })) {
                        this.pause_or_cancel(cx);
                    } else {
                        this.cancel_creation(window, cx);
                    }
                })),
            )
            .footer(
                button("create-destination", action_label)
                    .primary()
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.start_creation(window, cx);
                    })),
            )
            .body(body, cx)
    }

    fn s3_panel(&self, max_height: Pixels, cx: &Context<Self>) -> AnyElement {
        let Some(panel) = &self.s3_open else {
            return div().into_any_element();
        };
        if let Some(step) = &panel.setup {
            return self.setup_panel(step, panel.error.as_deref(), max_height, cx);
        }
        if let Some(folder) = &panel.folder {
            return self.folder_panel(folder, max_height, cx);
        }
        let browsing = self
            .s3_uri
            .read(cx)
            .value()
            .trim()
            .parse::<gaga_app::s3::S3Uri>()
            .is_ok_and(|uri| uri.key().is_empty() || uri.key().ends_with('/'));
        let busy = self.busy.is_some();
        let body = v_flex()
            .gap(px(12.))
            .child(caption(
                if panel.restore_index {
                    "Browse a folder or enter the matching .gga to review your selection."
                } else {
                    "Browse a bucket or folder, or open a .gga archive or .ggi index."
                },
                cx,
            ))
            .child(
                field("s3-uri", "S3 location", "S3 location", &self.s3_uri, busy).child(
                    caption(
                        "For folders, use s3://my-archive/archives/ with a trailing slash.",
                        cx,
                    )
                    .px(px(2.)),
                ),
            )
            .child(field(
                "s3-version",
                "Version ID",
                "S3 version ID",
                &self.s3_version,
                busy,
            ))
            .child(
                h_flex()
                    .gap(px(12.))
                    .items_start()
                    .child(
                        field(
                            "s3-profile",
                            "AWS profile",
                            "AWS profile",
                            &self.s3_profile,
                            busy,
                        )
                        .flex_1(),
                    )
                    .child(
                        field(
                            "s3-region",
                            "AWS region",
                            "AWS region",
                            &self.s3_region,
                            busy,
                        )
                        .flex_1(),
                    ),
            )
            .child(
                caption(
                    "Leave profile and region blank to use the AWS environment \
                     and SDK configuration. Opening never requests restoration.",
                    cx,
                )
                .px(px(2.)),
            )
            .when(
                !panel.restore_index && !self.restores.bookmarks.is_empty(),
                |body| body.child(self.restore_bookmarks(cx)),
            );
        let mut dialog = Dialog::new(
            "s3-panel",
            if panel.restore_index {
                "Restore from Index"
            } else {
                "Open S3 Location"
            },
            500.,
            max_height,
        )
        .header(self.saved_button(cx))
        .header(self.save_button(cx))
        .error(panel.error.clone());
        if !panel.restore_index {
            dialog = dialog
                .footer(
                    button("s3-setup", "Set Up AWS…")
                        .ghost()
                        .on_click(cx.listener(|this, _, w, cx| this.open_setup(w, cx))),
                )
                .footer(div().flex_1());
        }
        dialog = dialog
            .footer(
                button("s3-cancel", "Cancel")
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, window, cx| this.close_s3_panel(window, cx))),
            )
            .footer(
                button("s3-restore", "Restore…")
                    .disabled(busy || browsing)
                    .tooltip("Check archive status and review restore options")
                    .on_click(cx.listener(|this, _, w, cx| this.review_restore(w, cx))),
            );
        if !panel.restore_index || browsing {
            dialog = dialog.footer(
                button("s3-open", if browsing { "Browse" } else { "Open" })
                    .primary()
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, window, cx| this.submit_s3(window, cx))),
            );
        }
        dialog.body(body, cx)
    }

    fn pack_job(&self, job: &PackJobStatus, panel: &JobsView) -> JobRow {
        let resuming = self.resuming_jobs.contains_key(&job.id);
        let noun = if job.total_entries == 1 {
            "entry"
        } else {
            "entries"
        };
        JobRow {
            id: job.id.clone(),
            icon: IconName::Archive,
            name: job
                .destination
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned(),
            detail: job.destination.to_string_lossy().into_owned(),
            phase: job.phase.as_str(),
            status: if resuming && !job.running {
                "starting"
            } else if job.running {
                "running"
            } else if job.pause_requested && job.phase == JobPhase::Writing {
                "paused"
            } else {
                "idle"
            },
            progress: format!(
                "{}/{} {noun} · {}",
                job.completed_entries,
                job.total_entries,
                bytes(job.durable_bytes)
            ),
            done: percent(job.completed_entries as f64, job.total_entries as f64),
            running: job.running,
            pausing: job.running && job.pause_requested,
            controls: job_controls(job, resuming, panel.pending.is_some()),
        }
    }

    fn s3_job(&self, job: &UploadJobStatus, panel: &JobsView) -> JobRow {
        let resuming = self.resuming_jobs.contains_key(&job.id);
        JobRow {
            id: job.id.clone(),
            icon: IconName::CloudUpload,
            name: sentence(s3_job_kind(job)),
            detail: format!("S3 · {}", s3_aws_hint(job)),
            phase: job.phase.as_str(),
            status: s3_job_status(job, resuming),
            progress: s3_job_progress(job),
            done: percent(job.confirmed_bytes as f64, job.archive_bytes as f64),
            running: job.running,
            pausing: job.running && job.pause_requested,
            controls: s3_job_controls(job, resuming, panel.pending.is_some()),
        }
    }

    fn job_row(&self, job: JobRow, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let (can_pause, can_resume, can_cancel) = job.controls;
        let tone = match job.status {
            "running" | "starting" => theme.info,
            "paused" => theme.warning,
            _ => theme.muted_foreground,
        };
        let (cancel_id, action_id) = (job.id.clone(), job.id.clone());
        card(cx)
            .p(px(12.))
            .gap(px(10.))
            .child(
                h_flex()
                    .gap(px(10.))
                    .child(
                        Icon::new(job.icon)
                            .with_size(px(18.))
                            .text_color(theme.muted_foreground),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .text_ellipsis_middle()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(job.name),
                            )
                            .child(caption(job.detail, cx).truncate().text_ellipsis_middle()),
                    )
                    .child(pill(
                        format!("{} · {}", sentence(job.phase), job.status),
                        tone,
                    )),
            )
            .child(
                Progress::new(format!("job-progress-{}", job.id))
                    .accessibility_label("Job progress")
                    .h(px(4.))
                    .color(tone)
                    .value(job.done),
            )
            .child(
                h_flex()
                    .gap(px(8.))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(12.))
                                    .line_height(px(16.))
                                    .child(job.progress),
                            )
                            .child(caption(job.id.clone(), cx).truncate()),
                    )
                    .child(
                        danger_button(format!("job-cancel-{}", job.id), "Cancel", cx)
                            .disabled(!can_cancel)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.job_action(cancel_id.clone(), JobAction::Cancel, cx);
                            })),
                    )
                    .child(if job.running {
                        button(
                            format!("job-pause-{}", job.id),
                            if job.pausing { "Pausing…" } else { "Pause" },
                        )
                        .disabled(!can_pause)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.job_action(action_id.clone(), JobAction::Pause, cx);
                        }))
                    } else {
                        button(format!("job-resume-{}", job.id), "Resume")
                            .disabled(!can_resume)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.resume_job(action_id.clone(), cx);
                            }))
                    }),
            )
    }

    fn jobs_panel(&self, max_height: Pixels, cx: &Context<Self>) -> AnyElement {
        let Some(panel) = &self.jobs else {
            return div().into_any_element();
        };
        let theme = cx.theme();
        let empty = panel.jobs.is_empty() && panel.s3_jobs.is_empty();
        let errors: Vec<_> = [panel.action_error.as_ref(), panel.load_error.as_ref()]
            .into_iter()
            .flatten()
            .cloned()
            .collect();
        let jobs = panel
            .jobs
            .iter()
            .map(|job| self.pack_job(job, panel))
            .chain(panel.s3_jobs.iter().map(|job| self.s3_job(job, panel)));
        let body = v_flex()
            .gap(px(10.))
            .child(caption(
                "Local packing and S3 upload jobs in the shared CLI and desktop job store.",
                cx,
            ))
            .when(empty && errors.is_empty(), |body| {
                body.child(
                    v_flex()
                        .items_center()
                        .gap(px(8.))
                        .py(px(28.))
                        .text_color(theme.muted_foreground)
                        .child(Icon::new(IconName::ListTodo).with_size(px(24.)))
                        .child(if panel.loaded {
                            "No packing or upload jobs."
                        } else {
                            "Loading jobs…"
                        }),
                )
            })
            .children(jobs.map(|job| self.job_row(job, cx)));
        let mut dialog = Dialog::new("jobs-panel", "Jobs", 560., max_height);
        if !errors.is_empty() {
            dialog = dialog.error(Some(errors.join("\n")));
        }
        if panel.pending.is_some() {
            dialog = dialog
                .footer(caption("Updating job…", cx).px(px(6.)))
                .footer(div().flex_1());
        }
        dialog
            .footer(
                button("jobs-refresh", "Refresh")
                    .disabled(panel.pending.is_some())
                    .on_click(cx.listener(|this, _, _, cx| {
                        let generation = if let Some(panel) = &mut this.jobs {
                            panel.action_error = None;
                            Some(panel.generation)
                        } else {
                            None
                        };
                        if let Some(generation) = generation {
                            cx.notify();
                            this.refresh_jobs(generation, cx);
                        }
                    })),
            )
            .footer(
                button("jobs-close", "Close")
                    .primary()
                    .disabled(panel.pending.is_some())
                    .on_click(cx.listener(|this, _, window, cx| this.close_jobs(window, cx))),
            )
            .body(body, cx)
    }

    fn busy_panel(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let Some(Busy::Running {
            label,
            token,
            progress,
            show_bytes,
            job_id,
            pause_requested,
        }) = &self.busy
        else {
            return None;
        };
        // The rendered action owns the token of this operation only.
        let cancelled = token.check().is_err();
        let pausing = job_id.is_some();
        let status = if *pause_requested {
            "Pausing…"
        } else if cancelled {
            if pausing {
                "Stopping…"
            } else {
                "Cancelling…"
            }
        } else {
            *label
        };
        let noun = if progress.completed_entries == 1 {
            "entry"
        } else {
            "entries"
        };
        let stats = if let Some(step) = self.s3_open.as_ref().and_then(|p| p.setup.as_ref()) {
            match step {
                crate::setup::Wizard::Form(_) => "Checking access only. No changes to AWS.",
                crate::setup::Wizard::Review(_) => {
                    "Cancelling cannot undo a request already sent to S3."
                }
            }
            .to_owned()
        } else if *show_bytes {
            format!(
                "{} {noun} · {} read · {} written",
                progress.completed_entries,
                bytes(progress.input_bytes),
                bytes(progress.output_bytes)
            )
        } else {
            format!("{} {noun}", progress.completed_entries)
        };
        let theme = cx.theme();
        Some(scrim(
            v_flex()
                .w(px(400.))
                .p(px(18.))
                .gap(px(14.))
                .rounded(px(12.))
                .shadow_lg()
                .border_1()
                .border_color(theme.input)
                .bg(theme.popover)
                .child(
                    h_flex()
                        .gap(px(16.))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.))
                                .child(div().font_weight(FontWeight::MEDIUM).child(status))
                                .child(caption(stats, cx)),
                        )
                        .child(
                            button("cancel", if pausing { "Pause" } else { "Cancel" })
                                .disabled(cancelled || *pause_requested)
                                .on_click(cx.listener(|this, _, _, cx| this.pause_or_cancel(cx))),
                        ),
                )
                .child(
                    Progress::new("busy-progress")
                        .accessibility_label(status)
                        .h(px(4.))
                        .loading(true),
                ),
            cx,
        ))
    }
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let viewport = window.viewport_size();
        let rail = viewport.width < px(RAIL_BELOW);
        let max_height = viewport.height - px(40.);
        let mut root = v_flex()
            .id("desktop")
            .size_full()
            .track_focus(&self.focus)
            .font_family(".SystemUIFont")
            .text_size(px(13.))
            .text_color(cx.theme().foreground)
            .bg(cx.theme().title_bar)
            .capture_key_down(cx.listener(Self::key_down))
            // GPUI 0.3 suppresses hover (including drop targets) after typing.
            // FileDrop::Entered supplies a move but does not switch the input
            // modality. Forward that move after dispatch so the drop can land.
            .on_drag_move::<ExternalPaths>(|drag, window, cx| {
                if window.last_input_was_keyboard() {
                    let movement = drag.event.clone();
                    window.defer(cx, move |window, cx| {
                        if cx.has_active_drag() && window.last_input_was_keyboard() {
                            window.dispatch_event(PlatformInput::MouseMove(movement), cx);
                        }
                    });
                }
            })
            .on_drop(cx.listener(Self::drop_paths));
        let sheet = h_flex()
            .items_stretch()
            .flex_1()
            .min_w_0()
            .mr(px(SHEET_MARGIN))
            .mb(px(SHEET_MARGIN))
            .rounded(px(11.))
            .border_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().background)
            .map(|sheet| {
                if self.browser.is_some() {
                    sheet
                        .child(self.entries(window, cx))
                        .when(self.inspector, |sheet| sheet.child(self.inspector(cx)))
                } else {
                    sheet.child(self.welcome(cx))
                }
            });
        root = self
            .actions(root, cx)
            .child(self.toolbar(rail, window, cx))
            .child(
                h_flex()
                    .items_stretch()
                    .flex_1()
                    .min_h_0()
                    .child(self.sidebar(rail, cx))
                    .child(sheet),
            );
        if let Some(message) = &self.notice {
            root = root.child(self.toast(message, cx));
        }
        if let Some(dialog) = &self.locations.dialog {
            return root.child(self.locations_panel(dialog, max_height, cx));
        }
        if self.create_options.is_some() {
            root = root.child(self.creation_panel(max_height, cx));
        }
        if self.s3_open.is_some() && !matches!(&self.busy, Some(Busy::Running { .. })) {
            root = root.child(self.s3_panel(max_height, cx));
        }
        if self.restores.panel.is_some() {
            root = root.child(self.restore_panel(max_height, cx));
        }
        if self.jobs.is_some() {
            root = root.child(self.jobs_panel(max_height, cx));
        }
        root.children(self.busy_panel(cx))
    }
}
