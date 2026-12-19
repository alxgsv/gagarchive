use super::{Busy, Desktop, Pairing, Request, Row};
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

fn bytes(value: u64) -> String {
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
            .disabled(self.busy.is_some())
            .on_click(cx.listener(|this, _, window, cx| this.choose(Request::Open, window, cx)))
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
                    self.open_button(cx)
                        .ghost()
                        .icon(IconName::FolderOpen)
                        .tooltip("Open…"),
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
                        .disabled(self.busy.is_some())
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
                            .disabled(self.busy.is_some())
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
                    .child("Drop a .gga archive or a .ggi index here."),
            )
            .child(
                self.open_button(cx)
                    .primary()
                    .small()
                    .rounded(px(7.))
                    .w(px(146.))
                    .h(px(28.))
                    .label("Open File…"),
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
                let selected = index == self.selected;
                let active = selected && focused;
                let tint = if active {
                    theme.button_primary_foreground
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
                    .aria_selected(selected)
                    .aria_label(row.path.clone())
                    .h(px(26.))
                    .flex_shrink_0()
                    .px(px(9.))
                    .gap(px(6.))
                    .rounded(px(5.))
                    .when(index % 2 == 1, |r| r.bg(theme.foreground.opacity(0.045)))
                    .when(selected, |r| r.bg(theme.foreground.opacity(0.13)))
                    .when(active, |r| {
                        r.bg(theme.button_primary)
                            .text_color(theme.button_primary_foreground)
                    })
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
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.select(index, window, cx)),
                    )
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
                        .disabled(self.busy.is_some() || page.offset == 0)
                        .on_click(cx.listener(|this, _, w, cx| this.turn_page(false, w, cx))),
                )
            })
            .child(label)
            .when(paginated, |bar| {
                bar.child(
                    Button::new("next")
                        .ghost()
                        .small()
                        .icon(IconName::ChevronRight)
                        .tooltip("Next Page")
                        .disabled(self.busy.is_some() || end >= page.total)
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
        let Some(row) = self.page.rows.get(self.selected) else {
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
            "Open the matching .gga archive to extract files."
        } else if row.directory {
            "Includes all contents. Existing files are kept."
        } else {
            "Keeps the original path. Existing files are kept."
        };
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
                            .disabled(self.busy.is_some())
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
        if let Some(Busy::Running { label, token }) = &self.busy {
            // The rendered action owns the token of this operation only.
            let token = token.clone();
            let cancelled = token.check().is_err();
            root = root.child(
                v_flex()
                    .absolute()
                    .inset_0()
                    .occlude()
                    .bg(black().opacity(0.15))
                    .items_center()
                    .justify_center()
                    .child(
                        h_flex()
                            .p_5()
                            .gap_5()
                            .rounded_lg()
                            .shadow_lg()
                            .bg(cx.theme().sidebar)
                            .child(if cancelled { "Cancelling…" } else { *label })
                            .child(
                                Button::new("cancel")
                                    .label("Cancel")
                                    .disabled(cancelled)
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        token.cancel();
                                        cx.notify();
                                    })),
                            ),
                    ),
            );
        }
        root
    }
}
