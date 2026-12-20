//! Colors and the pieces shared by every panel. Surfaces step away from one
//! base color: the window frame sits behind it, cards and controls above it.
use super::*;
use gpui_kit::component::input::InputState;

fn mix(from: u32, to: u32, amount: f32) -> u32 {
    [16, 8, 0].into_iter().fold(0, |color, shift| {
        let channel = |value: u32| ((value >> shift) & 255) as f32;
        let mixed = channel(from) * (1. - amount) + channel(to) * amount;
        color | ((mixed.round() as u32) << shift)
    })
}

pub fn init_theme(cx: &mut App) {
    set_appearance(cx.window_appearance(), cx);
}

pub fn set_appearance(appearance: WindowAppearance, cx: &mut App) {
    Theme::change(appearance, None, cx);
    Theme::update(cx, |theme| {
        let dark = theme.is_dark();
        let pick = |day: f32, night: f32| if dark { night } else { day };
        let color = |day: u32, night: u32| Hsla::from(rgb(if dark { night } else { day }));
        let (base, ink) = if dark {
            (0x17191d, 0xeeeeef)
        } else {
            (0xffffff, 0x1b1b1e)
        };
        let tint = |day, night| Hsla::from(rgb(mix(base, ink, pick(day, night))));
        #[cfg(target_os = "macos")]
        let accent = crate::macos::accent().unwrap_or_else(|| color(0x007aff, 0x0a84ff));
        #[cfg(not(target_os = "macos"))]
        let accent = color(0x007aff, 0x0a84ff);
        theme.font_family = ".SystemUIFont".into();
        theme.radius = px(6.);
        let c = &mut theme.colors;
        let frame = color(mix(0xffffff, 0xe8e8e2, 0.6), mix(base, 0, 0.32));
        c.title_bar = frame;
        c.sidebar = frame;
        c.background = tint(0., 0.);
        c.popover = tint(0.033, 0.03);
        c.group_box = tint(0., 0.075);
        c.foreground = tint(1., 1.);
        c.popover_foreground = c.foreground;
        c.muted_foreground = tint(0.66, 0.6);
        c.border = tint(0.10, 0.11);
        c.input = tint(0.17, 0.19);
        c.ring = accent;

        c.button = tint(0.02, 0.12);
        c.button_hover = tint(0.065, 0.18);
        c.button_active = tint(0.10, 0.22);
        c.button_foreground = c.foreground;
        c.secondary = tint(0.055, 0.12);
        c.secondary_hover = tint(0.095, 0.18);
        c.secondary_active = tint(0.13, 0.22);
        c.secondary_foreground = c.foreground;
        c.button_secondary = c.secondary;
        c.button_secondary_hover = c.secondary_hover;
        c.button_secondary_active = c.secondary_active;
        c.button_secondary_foreground = c.foreground;

        let solid = c.foreground;
        c.primary = solid;
        c.button_primary = solid;
        c.button_primary_hover = tint(0.88, 0.88);
        c.button_primary_active = tint(0.78, 0.78);
        c.button_primary_foreground = color(0xffffff, mix(base, 0, 0.28));
        c.primary_foreground = c.button_primary_foreground;

        // Ghost buttons halve this color in dark mode.
        c.accent = c.foreground.opacity(pick(0.05, 0.13));
        c.accent_foreground = c.foreground;
        c.list_hover = c.foreground.opacity(pick(0.04, 0.05));
        c.list_active = c.foreground.opacity(pick(0.075, 0.095));
        c.switch = tint(0.32, 0.24);
        c.switch_thumb = white();

        c.warning = color(0x9a6700, 0xe5c07b);
        c.danger = color(0xc93c2c, 0xf0705f);
        c.info = color(0x2f6fe4, 0x76a8ff);
        c.success = color(0x1a7f37, 0xa6bd91);
        c.progress_bar = c.info;
    });
}

/// Icons and shortcut hints, one step quieter than secondary text.
pub(super) fn dim(cx: &App) -> Hsla {
    cx.theme().muted_foreground.opacity(0.75)
}

pub(super) fn caption(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_size(px(11.5))
        .line_height(px(16.))
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

pub(super) fn heading(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .px(px(2.))
        .text_size(px(12.))
        .line_height(px(16.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(cx.theme().muted_foreground)
        .child(text.into())
}

pub(super) fn card(cx: &App) -> Div {
    v_flex()
        .w_full()
        .flex_shrink_0()
        .rounded(px(8.))
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().group_box)
}

/// A card whose rows are separated by hairlines.
pub(super) fn rows(rows: impl IntoIterator<Item = Div>, cx: &App) -> Div {
    let border = cx.theme().border;
    card(cx).children(
        rows.into_iter().enumerate().map(move |(index, row)| {
            row.when(index > 0, |row| row.border_t_1().border_color(border))
        }),
    )
}

/// A titled section of a dialog.
pub(super) fn group(title: &'static str, body: impl IntoElement, cx: &App) -> Div {
    v_flex()
        .w_full()
        .flex_shrink_0()
        .gap(px(6.))
        .child(heading(title, cx))
        .child(body)
}

/// An option: what it is, what it does, and the control that changes it.
pub(super) fn option(
    title: &'static str,
    about: impl Into<SharedString>,
    control: impl IntoElement,
    cx: &App,
) -> Div {
    h_flex()
        .w_full()
        .min_h(px(44.))
        .px(px(12.))
        .py(px(9.))
        .gap(px(12.))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    div()
                        .text_size(px(13.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(title),
                )
                .child(caption(about, cx)),
        )
        .child(div().flex_shrink_0().child(control))
}

/// A read-only value in a card.
pub(super) fn property(label: &'static str, value: impl Into<SharedString>, cx: &App) -> Div {
    h_flex()
        .w_full()
        .items_start()
        .px(px(12.))
        .py(px(7.))
        .gap(px(12.))
        .text_size(px(12.))
        .line_height(px(17.))
        .child(
            div()
                .w(px(104.))
                .flex_shrink_0()
                .text_color(cx.theme().muted_foreground)
                .child(label),
        )
        .child(div().flex_1().min_w_0().child(value.into()))
}

pub(super) fn field(
    id: &'static str,
    name: &'static str,
    announced: &'static str,
    input: &Entity<InputState>,
    disabled: bool,
) -> Div {
    v_flex()
        .min_w_0()
        .gap(px(5.))
        .child(
            div()
                .px(px(2.))
                .text_size(px(12.))
                .line_height(px(16.))
                .font_weight(FontWeight::MEDIUM)
                .child(name),
        )
        .child(
            Input::new(input)
                .id(id)
                .aria_label(announced)
                .small()
                .h(px(28.))
                .text_size(px(13.))
                .disabled(disabled),
        )
}

pub(super) fn pill(text: impl Into<SharedString>, tone: Hsla) -> Div {
    div()
        .flex_shrink_0()
        .px(px(6.))
        .py(px(1.))
        .rounded(px(4.))
        .bg(tone.opacity(0.12))
        .text_size(px(10.5))
        .line_height(px(15.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(tone)
        .child(text.into())
}

pub(super) fn error_text(message: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_size(px(12.))
        .line_height(px(17.))
        .text_color(cx.theme().danger)
        .child(message.into())
}

pub(super) fn button(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Button {
    Button::new(id)
        .xsmall()
        .h(px(26.))
        .px(px(10.))
        .font_weight(FontWeight::MEDIUM)
        .label(label)
}

pub(super) fn icon_button(
    id: impl Into<ElementId>,
    icon: IconName,
    label: impl Into<SharedString>,
) -> Button {
    Button::new(id)
        .ghost()
        .small()
        .size(px(28.))
        .icon(icon)
        .tooltip(label)
}

/// One choice of a segmented control. Wrap the choices in [`segmented`].
pub(super) fn segment(id: &'static str, label: &'static str, selected: bool, cx: &App) -> Button {
    let theme = cx.theme();
    Button::new(id)
        .ghost()
        .xsmall()
        .h(px(24.))
        .font_weight(FontWeight::MEDIUM)
        .px(px(10.))
        .label(label)
        .selected(selected)
        .border_1()
        .map(|button| {
            if selected {
                button.bg(theme.button).border_color(theme.input)
            } else {
                button
                    .border_color(theme.transparent)
                    .text_color(theme.muted_foreground)
            }
        })
}

pub(super) fn segmented(choices: impl IntoIterator<Item = Button>, cx: &App) -> Div {
    h_flex()
        .p(px(2.))
        .gap(px(2.))
        .rounded(px(8.))
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().sidebar)
        .children(choices)
}

/// Covers the window so only the panel on top takes input.
pub(super) fn scrim(panel: impl IntoElement, cx: &App) -> AnyElement {
    v_flex()
        .absolute()
        .inset_0()
        .occlude()
        .bg(black().opacity(if cx.theme().is_dark() { 0.45 } else { 0.2 }))
        .items_center()
        .justify_center()
        .child(panel)
        .into_any_element()
}

/// A modal panel: title row, scrolling body, then an error and actions that
/// stay in view.
pub(super) struct Dialog {
    id: &'static str,
    title: SharedString,
    width: f32,
    max_height: Pixels,
    header: Vec<AnyElement>,
    error: Option<SharedString>,
    footer: Vec<AnyElement>,
}

impl Dialog {
    pub fn new(
        id: &'static str,
        title: impl Into<SharedString>,
        width: f32,
        max_height: Pixels,
    ) -> Self {
        Self {
            id,
            title: title.into(),
            width,
            max_height,
            header: Vec::new(),
            error: None,
            footer: Vec::new(),
        }
    }

    pub fn header(mut self, action: impl IntoElement) -> Self {
        self.header.push(action.into_any_element());
        self
    }

    pub fn error(mut self, error: Option<impl Into<SharedString>>) -> Self {
        self.error = error.map(Into::into);
        self
    }

    pub fn footer(mut self, action: impl IntoElement) -> Self {
        self.footer.push(action.into_any_element());
        self
    }

    pub fn body(self, body: impl IntoElement, cx: &App) -> AnyElement {
        let theme = cx.theme();
        scrim(
            v_flex()
                .id(self.id)
                .w(px(self.width))
                .max_h(self.max_height)
                .rounded(px(12.))
                .shadow_lg()
                .border_1()
                .border_color(theme.input)
                .bg(theme.popover)
                .child(
                    h_flex()
                        .h(px(48.))
                        .flex_shrink_0()
                        .pl(px(18.))
                        .pr(px(12.))
                        .gap(px(6.))
                        .border_b_1()
                        .border_color(theme.border)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(15.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(self.title),
                        )
                        .children(self.header),
                )
                .child(
                    v_flex()
                        .id(format!("{}-body", self.id))
                        .min_h_0()
                        .overflow_y_scrollbar()
                        .child(
                            v_flex()
                                .flex_shrink_0()
                                .px(px(18.))
                                .py(px(16.))
                                .gap(px(14.))
                                .child(body),
                        ),
                )
                .when_some(self.error, |panel, error| {
                    panel.child(
                        error_text(error, cx)
                            .flex_shrink_0()
                            .px(px(18.))
                            .py(px(8.))
                            .border_t_1()
                            .border_color(theme.border)
                            .bg(theme.danger.opacity(0.08)),
                    )
                })
                .child(
                    h_flex()
                        .flex_shrink_0()
                        .px(px(12.))
                        .py(px(10.))
                        .gap(px(8.))
                        .justify_end()
                        .border_t_1()
                        .border_color(theme.border)
                        .children(self.footer),
                ),
            cx,
        )
    }
}
