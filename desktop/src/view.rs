mod locations;
mod restore;
mod setup;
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
        ActiveTheme as _, Disableable as _, Icon, Sizable as _, Theme, TitleBar,
        button::{Button, ButtonVariants as _},
        h_flex,
        input::Input,
        scroll::ScrollableElement as _,
        v_flex,
    },
    prelude::FluentBuilder as _,
    *,
};
use std::sync::{Arc, LazyLock};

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

pub fn init_theme(cx: &mut App) {
    set_appearance(cx.window_appearance(), cx);
}

pub fn set_appearance(appearance: WindowAppearance, cx: &mut App) {
    Theme::change(appearance, None, cx);
    Theme::update(cx, |theme| {
        let dark = theme.is_dark();
        let color = |day, night| Hsla::from(rgb(if dark { night } else { day }));
        #[cfg(target_os = "macos")]
        let accent = super::macos::accent().unwrap_or_else(|| color(0x007aff, 0x0a84ff));
        #[cfg(not(target_os = "macos"))]
        let accent = color(0x007aff, 0x0a84ff);
        theme.font_family = ".SystemUIFont".into();
        theme.radius = px(7.);
        let c = &mut theme.colors;
        c.background = color(0xffffff, 0x1e1e1e);
        c.foreground = color(0x202022, 0xf3f3f5);
        c.muted_foreground = color(0x68686d, 0xb3b3ba);
        c.title_bar = color(0xf5f5f6, 0x303032);
        c.sidebar = color(0xf9f9fa, 0x262628);
        c.border = color(0xdcdcdf, 0x424246);
        c.input = color(0xd4d4d6, 0x505053);
        c.button_primary = accent;
        c.button_primary_hover = accent.blend(black().opacity(0.08));
        c.button_primary_active = accent.blend(black().opacity(0.18));
        // Light accent colors (especially yellow) need a dark label.
        let rgb = accent.to_rgb();
        let brightness = 0.299 * rgb.r + 0.587 * rgb.g + 0.114 * rgb.b;
        c.button_primary_foreground = if brightness > 0.6 { black() } else { white() };
        c.ring = accent;
    });
}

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

    fn open_button(&self, cx: &Context<Self>) -> Button {
        Button::new("open")
            .disabled(self.is_locked())
            .on_click(cx.listener(|this, _, window, cx| this.choose(Request::Open, window, cx)))
    }

    fn s3_button(&self, cx: &Context<Self>) -> Button {
        Button::new("open-s3")
            .disabled(self.is_locked())
            .on_click(cx.listener(|this, _, window, cx| this.open_s3_panel(window, cx)))
    }

    fn new_archive_button(&self, cx: &Context<Self>) -> Button {
        Button::new("new-archive")
            .disabled(self.is_locked())
            .on_click(cx.listener(|this, _, window, cx| this.new_archive(window, cx)))
    }

    fn jobs_button(&self, cx: &Context<Self>) -> Button {
        Button::new("jobs")
            .disabled(self.is_locked())
            .on_click(cx.listener(|this, _, window, cx| this.open_jobs(window, cx)))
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
        Button::new(id)
            .secondary()
            .small()
            .rounded(px(6.))
            .selected(selected)
            .disabled(self.busy.is_some())
            .label(label)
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
        Button::new(id)
            .secondary()
            .small()
            .rounded(px(6.))
            .selected(selected)
            .disabled(self.busy.is_some())
            .label(label)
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

    fn creation_s3_section(
        &self,
        options: &CreateOptions,
        busy: bool,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let estimate = options.s3_estimate.as_ref();
        let destination_hint = if options.is_upload() {
            "Enter a .gga key or keep the filename with s3://my-archive/archives/"
        } else {
            "Example: s3://my-archive/archives/photos.2024.gga"
        };
        let line = |label: &'static str, value: String| {
            h_flex()
                .items_start()
                .gap_2()
                .text_size(px(11.))
                .child(
                    div()
                        .w(px(78.))
                        .flex_shrink_0()
                        .text_color(theme.muted_foreground)
                        .child(label),
                )
                .child(div().flex_1().min_w_0().child(value))
        };
        v_flex()
            .gap_3()
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        h_flex().justify_between()
                            .child(div().text_size(px(12.)).font_weight(FontWeight::MEDIUM).child("S3 archive destination"))
                            .child(self.saved_button(cx)),
                    )
                    .child(
                        Input::new(&self.create_s3_uri)
                            .id("create-s3-uri")
                            .aria_label("S3 archive destination")
                            .small()
                            .h(px(27.))
                            .disabled(busy),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(theme.muted_foreground)
                            .child(destination_hint),
                    ),
            )
            .child(
                h_flex()
                    .gap_3()
                    .items_start()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child("AWS profile"),
                            )
                            .child(
                                Input::new(&self.create_s3_profile)
                                    .id("create-s3-profile")
                                    .aria_label("AWS profile")
                                    .small()
                                    .h(px(27.))
                                    .disabled(busy),
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child("AWS region"),
                            )
                            .child(
                                Input::new(&self.create_s3_region)
                                    .id("create-s3-region")
                                    .aria_label("AWS region")
                                    .small()
                                    .h(px(27.))
                                    .disabled(busy),
                            ),
                    ),
            )
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::MEDIUM)
                            .child("Archive storage class"),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(self.storage_class_button(
                                "storage-deep",
                                "Deep Archive",
                                ArchiveClass::DeepArchive,
                                cx,
                            ))
                            .child(self.storage_class_button(
                                "storage-standard",
                                "Standard",
                                ArchiveClass::Standard,
                                cx,
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(theme.muted_foreground)
                            .child(
                                "The sibling .ggi index is always published in Standard storage. \
                                 Leave profile and region blank to use the AWS environment and SDK configuration.",
                            ),
                    ),
            )
            .when_some(estimate, |section, estimate| {
                let bound = if options.is_upload() { "" } else { "≤ " };
                section.child(
                    v_flex()
                        .p_3()
                        .gap_1()
                        .rounded_md()
                        .border_1()
                        .border_color(theme.border)
                        .bg(theme.background)
                        .child(
                            div()
                                .text_size(px(12.))
                                .font_weight(FontWeight::MEDIUM)
                                .child("Transfer estimate"),
                        )
                        .child(line(
                            "Archive",
                            format!(
                                "{} ({}, {})",
                                estimate.archive(),
                                archive_class_label(estimate.storage_class),
                                estimate.storage_class.as_str()
                            ),
                        ))
                        .child(line(
                            "Index",
                            format!("{} (STANDARD)", estimate.index()),
                        ))
                        .child(line(
                            if options.is_upload() { "Size" } else { "Encoded size" },
                            format!(
                                "{bound}{} archive · {bound}{} index",
                                bytes(estimate.max_archive_bytes),
                                bytes(estimate.max_index_bytes)
                            ),
                        ))
                        .child(line("Part size", bytes(estimate.part_bytes)))
                        .child(line("Local scratch", bytes(estimate.scratch_bytes)))
                        .child(line("Stage prefix", estimate.stage_prefix.clone())),
                )
            })
            .into_any_element()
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
            .unwrap_or("selection");
        let source_path = options.source.to_string_lossy().into_owned();
        let compression_hint = match options.compression {
            Compression::Auto => "Samples files and compresses only when it saves space.",
            Compression::Store => "Stores files without compression.",
            Compression::Zstandard => "Always compresses with Zstandard.",
        };
        let index_hint = if options.external_index {
            "Creates a sibling .ggi index for browsing the archive while offline."
        } else {
            "The archive stores an embedded index only."
        };
        let destination_hint = if s3 {
            "Uploads directly to S3 and always publishes a sibling .ggi index in Standard storage."
        } else {
            "Writes an archive file to a local folder."
        };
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
        v_flex()
            .absolute()
            .inset_0()
            .occlude()
            .bg(black().opacity(0.15))
            .items_center()
            .justify_center()
            .child(
                v_flex()
                    .id("creation-panel")
                    .w(px(if s3 { 460. } else { 380. }))
                    .max_h(max_height)
                    .p_5()
                    .gap_3()
                    .rounded_lg()
                    .shadow_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.sidebar)
                    .child(
                        v_flex()
                            .flex_shrink_0()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(16.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(if upload { "Upload Archive to S3" } else { "New Archive" }),
                            )
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .child(format!("Source: {source_name}")),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(theme.muted_foreground)
                                    .child(source_path),
                            ),
                    )
                    .child(
                        v_flex()
                            .id("creation-body")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scrollbar()
                            .gap_3()
                            .pr_1()
                            .when(upload, |panel| {
                                panel.child(div().text_size(px(12.)).child(
                                    "Uploads the entire .gga unchanged and publishes a copy of its embedded index.",
                                ))
                            })
                            .when(!upload, |panel| panel.child(
                                v_flex()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .child("Destination"),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .child(
                                                Button::new("destination-local")
                                                    .secondary()
                                                    .small()
                                                    .rounded(px(6.))
                                                    .selected(!s3)
                                                    .disabled(busy)
                                                    .label("Local file")
                                                    .on_click(cx.listener(
                                                        |this, _, window, cx| {
                                                            this.select_creation_destination(
                                                                false, window, cx,
                                                            );
                                                        },
                                                    )),
                                            )
                                            .child(
                                                Button::new("destination-s3")
                                                    .secondary()
                                                    .small()
                                                    .rounded(px(6.))
                                                    .selected(s3)
                                                    .disabled(busy)
                                                    .label("S3 archive")
                                                    .on_click(cx.listener(
                                                        |this, _, window, cx| {
                                                            this.select_creation_destination(
                                                                true, window, cx,
                                                            );
                                                        },
                                                    )),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(theme.muted_foreground)
                                            .child(destination_hint),
                                    ),
                            ))
                            .when(s3, |panel| {
                                panel.child(self.creation_s3_section(options, busy, cx))
                            })
                            .when(!upload, |panel| panel.child(
                                v_flex()
                                    .gap_2()
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .child("Compression"),
                                    )
                                    .child(
                                        h_flex()
                                            .gap_2()
                                            .child(self.compression_button(
                                                "compression-auto",
                                                "Auto",
                                                Compression::Auto,
                                                cx,
                                            ))
                                            .child(self.compression_button(
                                                "compression-store",
                                                "Store",
                                                Compression::Store,
                                                cx,
                                            ))
                                            .child(self.compression_button(
                                                "compression-zstd",
                                                "Zstandard",
                                                Compression::Zstandard,
                                                cx,
                                            )),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(theme.muted_foreground)
                                            .child(compression_hint),
                                    ),
                            ))
                            .when(!s3, |panel| {
                                panel.child(
                                    v_flex()
                                        .gap_2()
                                        .child(
                                            Button::new("external-index")
                                                .secondary()
                                                .small()
                                                .rounded(px(6.))
                                                .selected(options.external_index)
                                                .disabled(busy)
                                                .label(if options.external_index {
                                                    "External .ggi index: on"
                                                } else {
                                                    "External .ggi index: off"
                                                })
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    if let Some(options) =
                                                        &mut this.create_options
                                                    {
                                                        options.external_index =
                                                            !options.external_index;
                                                        cx.notify();
                                                    }
                                                })),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(theme.muted_foreground)
                                                .child(index_hint),
                                        ),
                                )
                            })
                            .child(
                                v_flex()
                                    .gap_2()
                                    .child(
                                        Button::new("resumable")
                                            .secondary()
                                            .small()
                                            .rounded(px(6.))
                                            .selected(options.resumable)
                                            .disabled(busy || !job_store_available)
                                            .label(if !job_store_available {
                                                "Resumable: unavailable"
                                            } else if options.resumable {
                                                "Resumable: on"
                                            } else {
                                                "Resumable: off"
                                            })
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                if this.jobs_dir.is_some()
                                                    && let Some(options) =
                                                        &mut this.create_options
                                                {
                                                    options.resumable = !options.resumable;
                                                    options.s3_estimate = None;
                                                    options.error = None;
                                                    cx.notify();
                                                }
                                            })),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(theme.muted_foreground)
                                            .child(if !job_store_available {
                                                "Set GAGA_JOBS_DIR to use resumable jobs."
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
                                            }),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(theme.muted_foreground)
                                    .child(if s3 && options.s3_estimate.is_some() {
                                        "Reserve the local scratch space shown above. The archive and sibling .ggi are uploaded directly to S3."
                                    } else if s3 {
                                        "Reviewing the estimate shows archive, index and local scratch space. No S3 requests are sent."
                                    } else {
                                        "Packing uses temporary space next to the destination. Keep room for a staging copy."
                                    }),
                            ),
                    )
                    .when_some(options.error.as_ref(), |panel, error| {
                        panel.child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(12.))
                                .text_color(theme.danger)
                                .child(error.clone()),
                        )
                    })
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .justify_end()
                            .gap_2()
                            .child(
                                Button::new("create-cancel")
                                    .small()
                                    .label(if estimating_cancelled {
                                        "Cancelling…"
                                    } else {
                                        "Cancel"
                                    })
                                    .disabled(busy && (!estimating || estimating_cancelled))
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        if matches!(this.busy, Some(Busy::Estimating { .. })) {
                                            this.pause_or_cancel(cx);
                                        } else {
                                            this.cancel_creation(window, cx);
                                        }
                                    })),
                            )
                            .child(
                                Button::new("create-destination")
                                    .primary()
                                    .small()
                                    .rounded(px(7.))
                                    .label(action_label)
                                    .disabled(busy)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.start_creation(window, cx);
                                    })),
                            ),
                    ),
            )
            .into_any_element()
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
        let theme = cx.theme();
        let busy = self.busy.is_some();
        v_flex()
            .absolute()
            .inset_0()
            .occlude()
            .bg(black().opacity(0.15))
            .items_center()
            .justify_center()
            .child(
                v_flex()
                    .id("s3-panel")
                    .w(px(460.))
                    .max_h(max_height)
                    .overflow_y_scroll()
                    .p_5()
                    .gap_3()
                    .rounded_lg()
                    .shadow_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.sidebar)
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                h_flex().gap_2()
                                    .child(div().flex_1().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD)
                                        .child(if panel.restore_index { "Restore from Index" } else { "Open S3 Location" }))
                                    .child(self.saved_button(cx))
                                    .child(self.save_button(cx)),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(theme.muted_foreground)
                                    .child(
                                        if panel.restore_index {
                                            "Browse a folder or enter the matching .gga to review your selection."
                                        } else {
                                            "Browse a bucket or folder, or open a .gga archive or .ggi index."
                                        },
                                    ),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child("S3 location"),
                            )
                            .child(
                                Input::new(&self.s3_uri)
                                    .id("s3-uri")
                                    .aria_label("S3 location")
                                    .small()
                                    .h(px(27.))
                                    .disabled(busy),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(theme.muted_foreground)
                                    .child("For folders, use s3://my-archive/archives/ with a trailing slash."),
                            ),
                    )
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child("Version ID"),
                            )
                            .child(
                                Input::new(&self.s3_version)
                                    .id("s3-version")
                                    .aria_label("S3 version ID")
                                    .small()
                                    .h(px(27.))
                                    .disabled(busy),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_3()
                            .items_start()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .child("AWS profile"),
                                    )
                                    .child(
                                        Input::new(&self.s3_profile)
                                            .id("s3-profile")
                                            .aria_label("AWS profile")
                                            .small()
                                            .h(px(27.))
                                            .disabled(busy),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(px(12.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .child("AWS region"),
                                    )
                                    .child(
                                        Input::new(&self.s3_region)
                                            .id("s3-region")
                                            .aria_label("AWS region")
                                            .small()
                                            .h(px(27.))
                                            .disabled(busy),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(theme.muted_foreground)
                            .child(
                                "Leave profile and region blank to use the AWS environment \
                                 and SDK configuration. Opening never requests restoration.",
                            ),
                    )
                    .when_some(panel.error.as_ref(), |card, error| {
                        card.child(
                            div()
                                .text_size(px(12.))
                                .text_color(theme.danger)
                                .child(error.clone()),
                        )
                    })
                    .child(
                        h_flex()
                            .justify_end()
                            .gap_2()
                            .when(!panel.restore_index, |row| row
                                .child(Button::new("s3-setup").small().ghost().label("Set Up AWS…")
                                    .on_click(cx.listener(|this, _, w, cx| this.open_setup(w, cx))))
                                .child(div().flex_1()))
                            .child(
                                Button::new("s3-cancel")
                                    .small()
                                    .label("Cancel")
                                    .disabled(busy)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.close_s3_panel(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("s3-restore")
                                    .small()
                                    .label("Restore…")
                                    .disabled(busy || browsing)
                                    .tooltip("Check archive status and review restore options")
                                    .on_click(
                                        cx.listener(|this, _, w, cx| this.review_restore(w, cx)),
                                    ),
                            )
                            .when(!panel.restore_index || browsing, |row| row.child(
                                Button::new("s3-open")
                                    .primary()
                                    .small()
                                    .rounded(px(7.))
                                    .label(if browsing { "Browse" } else { "Open" })
                                    .disabled(busy)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.submit_s3(window, cx);
                                    })),
                            )),
                    )
                    .when(!panel.restore_index && !self.restores.bookmarks.is_empty(), |card| {
                        card.child(self.restore_bookmarks(cx))
                    }),
            )
            .into_any_element()
    }

    fn job_row(&self, job: &PackJobStatus, panel: &JobsView, cx: &Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let name = job
            .destination
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let path = job.destination.to_string_lossy().into_owned();
        let phase = job.phase.as_str();
        let resuming = self.resuming_jobs.contains_key(&job.id);
        let status = if resuming && !job.running {
            "starting"
        } else if job.running {
            "running"
        } else if job.pause_requested && job.phase == JobPhase::Writing {
            "paused"
        } else {
            "idle"
        };
        let noun = if job.total_entries == 1 {
            "entry"
        } else {
            "entries"
        };
        let progress = format!(
            "{}/{} {noun} · {}",
            job.completed_entries,
            job.total_entries,
            bytes(job.durable_bytes)
        );
        let (can_pause, can_resume, can_cancel) =
            job_controls(job, resuming, panel.pending.is_some());
        let pause_id = job.id.clone();
        let resume_id = job.id.clone();
        let cancel_id = job.id.clone();
        v_flex()
            .p_3()
            .gap_2()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .child(
                h_flex()
                    .justify_between()
                    .items_start()
                    .gap_3()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(name),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(theme.muted_foreground)
                                    .child(path),
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_shrink_0()
                            .items_end()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .text_color(theme.muted_foreground)
                                    .child(job.id.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(theme.muted_foreground)
                                    .child(format!("{phase} · {status}")),
                            ),
                    ),
            )
            .child(div().text_size(px(12.)).child(progress))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new(format!("job-pause-{}", job.id))
                            .small()
                            .label(if job.running && job.pause_requested {
                                "Pausing…"
                            } else {
                                "Pause"
                            })
                            .disabled(!can_pause)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.job_action(pause_id.clone(), JobAction::Pause, cx);
                            })),
                    )
                    .child(
                        Button::new(format!("job-resume-{}", job.id))
                            .small()
                            .label("Resume")
                            .disabled(!can_resume)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.resume_job(resume_id.clone(), cx);
                            })),
                    )
                    .child(
                        Button::new(format!("job-cancel-{}", job.id))
                            .danger()
                            .small()
                            .label("Cancel")
                            .disabled(!can_cancel)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.job_action(cancel_id.clone(), JobAction::Cancel, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn s3_job_row(
        &self,
        job: &UploadJobStatus,
        panel: &JobsView,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let kind = s3_job_kind(job);
        let phase = job.phase.as_str();
        let resuming = self.resuming_jobs.contains_key(&job.id);
        let status = s3_job_status(job, resuming);
        let progress = s3_job_progress(job);
        let aws = s3_aws_hint(job);
        let (can_pause, can_resume, can_cancel) =
            s3_job_controls(job, resuming, panel.pending.is_some());
        let pause_id = job.id.clone();
        let resume_id = job.id.clone();
        let cancel_id = job.id.clone();
        v_flex()
            .p_3()
            .gap_2()
            .rounded_md()
            .border_1()
            .border_color(theme.border)
            .bg(theme.background)
            .child(
                h_flex()
                    .justify_between()
                    .items_start()
                    .gap_3()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(kind),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(theme.muted_foreground)
                                    .child(format!("S3 · {aws}")),
                            ),
                    )
                    .child(
                        v_flex()
                            .flex_shrink_0()
                            .items_end()
                            .gap_1()
                            .child(
                                div()
                                    .text_size(px(10.))
                                    .text_color(theme.muted_foreground)
                                    .child(job.id.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(theme.muted_foreground)
                                    .child(format!("{phase} · {status}")),
                            ),
                    ),
            )
            .child(div().text_size(px(12.)).child(progress))
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new(format!("job-pause-{}", job.id))
                            .small()
                            .label(if job.running && job.pause_requested {
                                "Pausing…"
                            } else {
                                "Pause"
                            })
                            .disabled(!can_pause)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.job_action(pause_id.clone(), JobAction::Pause, cx);
                            })),
                    )
                    .child(
                        Button::new(format!("job-resume-{}", job.id))
                            .small()
                            .label("Resume")
                            .disabled(!can_resume)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.resume_job(resume_id.clone(), cx);
                            })),
                    )
                    .child(
                        Button::new(format!("job-cancel-{}", job.id))
                            .danger()
                            .small()
                            .label("Cancel")
                            .disabled(!can_cancel)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.job_action(cancel_id.clone(), JobAction::Cancel, cx);
                            })),
                    ),
            )
            .into_any_element()
    }

    fn jobs_panel(&self, cx: &Context<Self>) -> AnyElement {
        let Some(panel) = &self.jobs else {
            return div().into_any_element();
        };
        let theme = cx.theme();
        let mut list = v_flex()
            .id("jobs-list")
            .max_h(px(340.))
            .overflow_y_scroll()
            .gap_2()
            .pr_1();
        for error in [panel.action_error.as_ref(), panel.load_error.as_ref()]
            .into_iter()
            .flatten()
        {
            list = list.child(
                div()
                    .text_size(px(12.))
                    .text_color(theme.danger)
                    .child(error.clone()),
            );
        }
        if panel.jobs.is_empty() && panel.s3_jobs.is_empty() {
            if panel.load_error.is_none() && panel.action_error.is_none() {
                list = list.child(
                    div()
                        .text_size(px(12.))
                        .text_color(theme.muted_foreground)
                        .child(if panel.loaded {
                            "No packing or upload jobs."
                        } else {
                            "Loading jobs…"
                        }),
                );
            }
        } else {
            for job in &panel.jobs {
                list = list.child(self.job_row(job, panel, cx));
            }
            for job in &panel.s3_jobs {
                list = list.child(self.s3_job_row(job, panel, cx));
            }
        }
        v_flex()
            .absolute()
            .inset_0()
            .occlude()
            .bg(black().opacity(0.15))
            .items_center()
            .justify_center()
            .child(
                v_flex()
                    .w(px(620.))
                    .max_h(px(540.))
                    .p_5()
                    .gap_4()
                    .rounded_lg()
                    .shadow_lg()
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.sidebar)
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .gap_4()
                            .child(
                                v_flex()
                                    .gap_1()
                                    .child(
                                        div()
                                            .text_size(px(16.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .child("Jobs"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(theme.muted_foreground)
                                            .child(
                                                "Local packing and S3 upload jobs in the shared CLI and desktop job store.",
                                            ),
                                    ),
                            )
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(
                                        Button::new("jobs-refresh")
                                            .small()
                                            .label("Refresh")
                                            .disabled(panel.pending.is_some())
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                let generation =
                                                    if let Some(panel) = &mut this.jobs {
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
                                    .child(
                                        Button::new("jobs-close")
                                            .small()
                                            .label("Close")
                                            .disabled(panel.pending.is_some())
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.close_jobs(window, cx);
                                            })),
                                    ),
                            ),
                    )
                    .child(list)
                    .when(panel.pending.is_some(), |card| {
                        card.child(
                            div()
                                .text_size(px(11.))
                                .text_color(theme.muted_foreground)
                                .child("Updating job…"),
                        )
                    }),
            )
            .into_any_element()
    }

    fn toolbar(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        let inset = if cfg!(target_os = "macos") && !window.is_fullscreen() {
            90.
        } else {
            14.
        };
        let bar = TitleBar::new()
            .h(px(52.))
            .pl(px(inset))
            .pr(px(16.))
            .bg(theme.title_bar)
            .border_color(theme.border);
        let Some(browser) = &self.browser else {
            return bar.border_b_0();
        };
        let pairing = match browser.report.pairing {
            Pairing::Embedded => "Embedded index",
            Pairing::Matched => "Matched index",
            Pairing::Unchecked => "Index only",
        };
        let summary = format!("{}  ·  {pairing}", bytes(browser.report.info.archive_size));
        bar.child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_2()
                .pr_3()
                .child(img(MARK.clone()).size(px(30.)).flex_shrink_0())
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .truncate()
                                .text_ellipsis_middle()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_size(px(14.))
                                .line_height(px(18.))
                                .child(browser.name.clone()),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_color(theme.muted_foreground)
                                .text_size(px(11.))
                                .line_height(px(15.))
                                .child(summary),
                        ),
                ),
        )
        .child(
            h_flex()
                .gap_2()
                .child(
                    self.new_archive_button(cx)
                        .ghost()
                        .icon(IconName::Archive)
                        .tooltip("New Archive…"),
                )
                .child(
                    self.open_button(cx)
                        .ghost()
                        .icon(IconName::FolderOpen)
                        .tooltip("Open…"),
                )
                .child(
                    self.s3_button(cx)
                        .ghost()
                        .icon(IconName::Cloud)
                        .tooltip("Open S3 Location…"),
                )
                .child(
                    self.jobs_button(cx)
                        .ghost()
                        .icon(IconName::ListTodo)
                        .tooltip("Jobs…"),
                )
                .child(
                    Button::new("toggle-inspector")
                        .ghost()
                        .selected(self.inspector)
                        .icon(IconName::PanelRight)
                        .tooltip(if self.inspector {
                            "Hide Inspector"
                        } else {
                            "Show Inspector"
                        })
                        .disabled(self.is_locked())
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_inspector(cx))),
                )
                .child(div().w(px(1.)).h(px(20.)).mx_1().bg(theme.border))
                .child(
                    div().w(px(212.)).child(
                        Input::new(&self.filter)
                            .id("filter")
                            .aria_label("Search paths")
                            .small()
                            .h(px(27.))
                            .cleanable(true)
                            .disabled(self.is_locked())
                            .prefix(
                                Icon::new(IconName::Search)
                                    .small()
                                    .text_color(theme.muted_foreground),
                            ),
                    ),
                ),
        )
    }

    fn welcome(&self, cx: &Context<Self>) -> impl IntoElement {
        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .pb(px(52.))
            .child(img(MARK.clone()).size(px(106.)))
            .child(
                div()
                    .mt_2()
                    .text_size(px(25.))
                    .font_weight(FontWeight::BOLD)
                    .child("Gagarchive"),
            )
            .child(
                div()
                    .mt_1()
                    .mb_5()
                    .text_color(cx.theme().muted_foreground)
                    .child("Drop an archive, index, or folder here."),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        self.open_button(cx)
                            .primary()
                            .small()
                            .rounded(px(7.))
                            .w(px(120.))
                            .h(px(28.))
                            .label("Open File…"),
                    )
                    .child(
                        self.new_archive_button(cx)
                            .secondary()
                            .small()
                            .rounded(px(7.))
                            .w(px(120.))
                            .h(px(28.))
                            .label("New Archive…"),
                    )
                    .child(
                        self.s3_button(cx)
                            .secondary()
                            .small()
                            .rounded(px(7.))
                            .w(px(120.))
                            .h(px(28.))
                            .label("Open S3…"),
                    )
                    .child(
                        Button::new("upload-archive")
                            .secondary()
                            .small()
                            .rounded(px(7.))
                            .w(px(120.))
                            .h(px(28.))
                            .label("Upload to S3…")
                            .disabled(self.is_locked())
                            .on_click(cx.listener(|this, _, w, cx| this.upload_archive(w, cx))),
                    )
                    .child(
                        self.jobs_button(cx)
                            .secondary()
                            .small()
                            .rounded(px(7.))
                            .w(px(120.))
                            .h(px(28.))
                            .label("Jobs…"),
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
            .py(px(4.))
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
                let selected = index == self.selected;
                let active = selected && focused;
                let checked = self.checked.contains(&row.id);
                let is_selected = if single { selected } else { checked };
                let tint = if single && active {
                    theme.button_primary_foreground
                } else if checked {
                    theme.button_primary
                } else if active {
                    theme.foreground
                } else {
                    theme.muted_foreground
                };
                let checkbox_tint = if single && active {
                    theme.button_primary_foreground
                } else if checked {
                    theme.button_primary
                } else {
                    theme.muted_foreground
                };
                let size = if row.directory {
                    "—".into()
                } else {
                    bytes(row.original)
                };
                h_flex()
                    .id(("entry", row.id))
                    .role(Role::ListBoxOption)
                    .aria_selected(is_selected)
                    .aria_label(row.path.clone())
                    .h(px(26.))
                    .flex_shrink_0()
                    .px(px(9.))
                    .gap(px(6.))
                    .rounded(px(5.))
                    .when(index % 2 == 1, |r| r.bg(theme.foreground.opacity(0.045)))
                    .when(checked, |r| r.bg(theme.button_primary.opacity(0.18)))
                    .when(single && selected && !checked, |r| {
                        r.bg(theme.foreground.opacity(0.13))
                    })
                    .when(single && active, |r| {
                        r.bg(theme.button_primary)
                            .text_color(theme.button_primary_foreground)
                    })
                    .when(!single && active, |r| {
                        r.border_1().border_color(theme.button_primary)
                    })
                    .child(
                        Icon::new(if checked {
                            IconName::SquareCheck
                        } else {
                            IconName::Square
                        })
                        .with_size(px(14.))
                        .text_color(checkbox_tint),
                    )
                    .child(self.file_icon(row, 18., tint))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_ellipsis_middle()
                            .child(row.path.clone()),
                    )
                    .child(div().text_color(tint).text_size(px(12.)).child(size))
                    .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                        this.click_select(index, event.modifiers(), window, cx);
                    }))
            }))
            .vertical_scrollbar(&self.scroll);
        v_flex()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .bg(theme.background)
            .child(
                h_flex()
                    .h(px(25.))
                    .flex_shrink_0()
                    .px(px(17.))
                    .text_size(px(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme.muted_foreground)
                    .border_b_1()
                    .border_color(theme.border)
                    .child(div().flex_1().child("Path"))
                    .child(div().h(px(13.)).w(px(1.)).bg(theme.border))
                    .child(div().w(px(90.)).text_right().child("Size")),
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
        h_flex()
            .h(px(30.))
            .flex_shrink_0()
            .gap_2()
            .justify_center()
            .px_3()
            .border_t_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().sidebar)
            .text_color(cx.theme().muted_foreground)
            .text_size(px(12.))
            .when(paginated, |bar| {
                bar.child(
                    Button::new("previous")
                        .ghost()
                        .small()
                        .icon(IconName::ChevronLeft)
                        .tooltip("Previous Page")
                        .disabled(self.is_locked() || page.offset == 0)
                        .on_click(cx.listener(|this, _, w, cx| this.turn_page(false, w, cx))),
                )
            })
            .child(label)
            .when(
                self.browser
                    .as_ref()
                    .is_some_and(|browser| browser.local_archive().is_some()),
                |bar| {
                    bar.child(
                        Button::new("upload-current")
                            .small()
                            .label("Upload to S3…")
                            .disabled(self.is_locked())
                            .on_click(cx.listener(|this, _, w, cx| this.upload_current(w, cx))),
                    )
                },
            )
            .when(self.previous_folder.is_some(), |bar| {
                bar.child(
                    Button::new("back-to-s3")
                        .small()
                        .icon(IconName::ChevronLeft)
                        .label("S3 Folder")
                        .disabled(self.is_locked())
                        .on_click(cx.listener(|this, _, w, cx| this.back_to_folder(w, cx))),
                )
            })
            .when(self.has_detached_index(), |bar| {
                bar.child(
                    Button::new("index-restore")
                        .small()
                        .label("Restore…")
                        .disabled(self.is_locked())
                        .on_click(cx.listener(|this, _, w, cx| this.review_restore(w, cx))),
                )
            })
            .when(!self.restored_ids.is_empty(), |bar| {
                bar.child(
                    Button::new("show-all")
                        .small()
                        .label("Show All Files")
                        .disabled(self.is_locked())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.restored_ids.clear();
                            this.load_page(0, cx);
                        })),
                )
            })
            .when(paginated, |bar| {
                bar.child(
                    Button::new("next")
                        .ghost()
                        .small()
                        .icon(IconName::ChevronRight)
                        .tooltip("Next Page")
                        .disabled(self.is_locked() || end >= page.total)
                        .on_click(cx.listener(|this, _, w, cx| this.turn_page(true, w, cx))),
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
            .border_color(theme.border)
            .bg(theme.sidebar);
        let property = |label: &'static str, value: String| {
            h_flex()
                .items_start()
                .gap_2()
                .text_size(px(12.))
                .child(
                    div()
                        .flex_shrink_0()
                        .text_color(theme.muted_foreground)
                        .child(label),
                )
                .child(div().flex_1().min_w_0().text_right().child(value))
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
            return panel.child(
                v_flex()
                    .p_4()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("{} items selected", checked.len())),
                    )
                    .child(
                        div()
                            .border_t_1()
                            .border_color(theme.border)
                            .pt_3()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Information"),
                    )
                    .when(files > 0, |panel| {
                        panel.child(property(
                            if folders > 0 {
                                "Selected file size"
                            } else {
                                "Total size"
                            },
                            bytes(total),
                        ))
                    })
                    .when(files > 0, |panel| {
                        panel.child(property("Files", files.to_string()))
                    })
                    .when(folders > 0, |panel| {
                        panel.child(property("Folders", folders.to_string()))
                    })
                    .child(div().mt_2().border_t_1().border_color(theme.border).pt_4())
                    .when(!detached, |p| {
                        p.child(
                            Button::new("extract")
                                .primary()
                                .small()
                                .rounded(px(7.))
                                .h(px(27.))
                                .label("Extract Selected…")
                                .disabled(self.is_locked())
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.extract(window, cx)),
                                ),
                        )
                    })
                    .child(
                        div()
                            .text_center()
                            .text_size(px(12.))
                            .text_color(theme.muted_foreground)
                            .child(help),
                    ),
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
        panel.child(
            v_flex()
                .p_4()
                .gap_2()
                .child(
                    v_flex()
                        .items_center()
                        .text_center()
                        .py_3()
                        .child(self.file_icon(row, 84., theme.button_primary))
                        .child(
                            div()
                                .mt_3()
                                .text_size(px(15.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(name.to_owned()),
                        )
                        .child(
                            div()
                                .text_size(px(12.))
                                .text_color(theme.muted_foreground)
                                .child(if row.directory {
                                    "Folder".into()
                                } else {
                                    bytes(row.original)
                                }),
                        ),
                )
                .child(
                    div()
                        .border_t_1()
                        .border_color(theme.border)
                        .pt_3()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child("Information"),
                )
                .child(property("Location", parent.to_owned()))
                .when(!row.directory, |panel| {
                    panel
                        .child(property("Stored size", bytes(row.stored)))
                        .child(property(
                            "Compression",
                            if row.compressed { "Zstandard" } else { "None" }.into(),
                        ))
                })
                .child(div().mt_2().border_t_1().border_color(theme.border).pt_4())
                .when(!detached, |p| {
                    p.child(
                        Button::new("extract")
                            .primary()
                            .small()
                            .rounded(px(7.))
                            .h(px(27.))
                            .label(if row.directory {
                                "Extract Folder…"
                            } else {
                                "Extract File…"
                            })
                            .disabled(self.is_locked())
                            .on_click(cx.listener(|this, _, window, cx| this.extract(window, cx))),
                    )
                })
                .child(
                    div()
                        .text_center()
                        .text_size(px(12.))
                        .text_color(theme.muted_foreground)
                        .child(help),
                ),
        )
    }
}

impl Render for Desktop {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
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
        root = self.actions(root, cx).child(self.toolbar(window, cx));
        if self.browser.is_some() {
            root = root.child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(self.entries(window, cx))
                    .when(self.inspector, |body| body.child(self.inspector(cx))),
            );
        } else {
            root = root.child(self.welcome(cx));
        }
        if !self.restores.bookmarks.is_empty() {
            root = root.child(self.restore_summary(cx));
        }
        if let Some(message) = &self.notice {
            root =
                root.child(
                    h_flex()
                        .id("notice")
                        .role(Role::Status)
                        .bg(cx.theme().title_bar)
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .text_color(cx.theme().foreground)
                        .px_4()
                        .py_2()
                        .gap_2()
                        .child(div().flex_1().child(message.clone()))
                        .child(Button::new("dismiss").small().label("Dismiss").on_click(
                            cx.listener(|this, _, _, cx| {
                                this.notice = None;
                                cx.notify();
                            }),
                        )),
                );
        }
        if let Some(dialog) = &self.locations.dialog {
            return root.child(self.locations_panel(
                dialog,
                window.viewport_size().height - px(40.),
                cx,
            ));
        }
        if self.create_options.is_some() {
            let available = window.viewport_size().height - px(48.);
            let max_height = if available < px(360.) {
                px(360.)
            } else {
                available
            };
            root = root.child(self.creation_panel(max_height, cx));
        }
        if self.s3_open.is_some() && !matches!(&self.busy, Some(Busy::Running { .. })) {
            root = root.child(self.s3_panel(window.viewport_size().height - px(40.), cx));
        }
        if self.restores.panel.is_some() {
            root = root.child(self.restore_panel(window.viewport_size().height - px(40.), cx));
        }
        if self.jobs.is_some() {
            root = root.child(self.jobs_panel(cx));
        }
        if let Some(Busy::Running {
            label,
            token,
            progress,
            show_bytes,
            job_id,
            pause_requested,
        }) = &self.busy
        {
            // The rendered action owns the token of this operation only.
            let cancelled = token.check().is_err();
            let pause_requested = *pause_requested;
            let pausing = job_id.is_some();
            let progress = *progress;
            let show_bytes = *show_bytes;
            let status = if pause_requested {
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
            } else if show_bytes {
                format!(
                    "{} {noun} · {} read · {} written",
                    progress.completed_entries,
                    bytes(progress.input_bytes),
                    bytes(progress.output_bytes)
                )
            } else {
                format!("{} {noun}", progress.completed_entries)
            };
            root = root.child(
                v_flex()
                    .absolute()
                    .inset_0()
                    .occlude()
                    .bg(black().opacity(0.15))
                    .items_center()
                    .justify_center()
                    .child(
                        v_flex()
                            .p_5()
                            .gap_4()
                            .rounded_lg()
                            .shadow_lg()
                            .bg(cx.theme().sidebar)
                            .child(
                                h_flex()
                                    .gap_5()
                                    .items_center()
                                    .justify_between()
                                    .child(
                                        v_flex().gap_1().child(status).child(
                                            div()
                                                .text_size(px(12.))
                                                .text_color(cx.theme().muted_foreground)
                                                .child(stats),
                                        ),
                                    )
                                    .child(
                                        Button::new("cancel")
                                            .label(if pausing { "Pause" } else { "Cancel" })
                                            .disabled(cancelled || pause_requested)
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.pause_or_cancel(cx);
                                            })),
                                    ),
                            ),
                    ),
            );
        }
        root
    }
}
