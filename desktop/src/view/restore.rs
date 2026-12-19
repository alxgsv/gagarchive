use super::*;
use gaga_app::s3::{RestoreState, RestoreTier};

fn state_label(state: RestoreState) -> &'static str {
    match state {
        RestoreState::Cold => "In cold storage",
        RestoreState::Expired => "Temporary copy expired",
        RestoreState::Restoring => "Restore in progress",
        RestoreState::Restored => "Restored",
        RestoreState::Online => "Online",
    }
}

impl Desktop {
    pub(super) fn restore_bookmarks(&self, cx: &Context<Self>) -> impl IntoElement {
        let mut list = v_flex()
            .gap_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .pt_3()
            .child(div().font_weight(FontWeight::MEDIUM).child("S3 restores"))
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(cx.theme().muted_foreground)
                    .child("Forget removes the local bookmark. S3 continues the restore."),
            );
        for (i, entry) in self.restores.bookmarks.iter().enumerate() {
            let target = entry.target.clone();
            let forget = target.clone();
            let label = if entry.checking {
                "Checking S3…"
            } else {
                entry.state.map(state_label).unwrap_or("Status unavailable")
            };
            let version = target.observed_version().unwrap_or("unversioned");
            list = list.child(
                h_flex()
                    .gap_2()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .text_ellipsis_middle()
                                    .child(target.uri.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(cx.theme().muted_foreground)
                                    .child(format!("{label} · {version}")),
                            ),
                    )
                    .child(
                        Button::new(format!("restore-forget-{i}"))
                            .ghost()
                            .small()
                            .label("Forget")
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.forget_restore(&forget, cx)),
                            ),
                    )
                    .child(
                        Button::new(format!("restore-review-{i}"))
                            .small()
                            .label("Check")
                            .on_click(cx.listener(move |this, _, w, cx| {
                                this.review_target(target.clone(), w, cx)
                            })),
                    ),
            );
        }
        list
    }

    pub(super) fn restore_summary(&self, cx: &Context<Self>) -> impl IntoElement {
        let entries = &self.restores.bookmarks;
        let ready = entries
            .iter()
            .filter(|entry| entry.state.is_some_and(RestoreState::available))
            .count();
        let count = entries.len();
        h_flex()
            .flex_shrink_0()
            .px_4()
            .py_1()
            .gap_2()
            .border_t_1()
            .border_color(cx.theme().border)
            .bg(cx.theme().sidebar)
            .text_size(px(12.))
            .child(Icon::new(IconName::Cloud).small())
            .child(
                div()
                    .flex_1()
                    .child(format!("S3 restores · {ready} of {count} available")),
            )
            .child(
                Button::new("restore-list")
                    .small()
                    .label("View Restores…")
                    .disabled(self.is_locked())
                    .on_click(cx.listener(|this, _, w, cx| this.open_s3_panel(w, cx))),
            )
    }

    pub(super) fn restore_panel(&self, max_height: Pixels, cx: &Context<Self>) -> AnyElement {
        let Some(panel) = &self.restores.panel else {
            return div().into_any_element();
        };
        let theme = cx.theme();
        let target = &panel.target;
        let busy = panel.busy.is_some();
        let line = |title: &'static str, value: String| {
            h_flex()
                .items_start()
                .gap_2()
                .child(
                    div()
                        .w(px(104.))
                        .flex_shrink_0()
                        .text_color(theme.muted_foreground)
                        .child(title),
                )
                .child(div().flex_1().min_w_0().child(value))
        };
        let mut details = v_flex()
            .gap_2()
            .text_size(px(12.))
            .child(line("Archive", target.uri.clone()))
            .child(line(
                "Version",
                panel
                    .status
                    .as_ref()
                    .and_then(|status| status.object.version_id.as_deref())
                    .or_else(|| target.observed_version())
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        if panel.status.is_some() {
                            "Unversioned"
                        } else {
                            "Current"
                        }
                        .into()
                    }),
            ))
            .child(line(
                "AWS profile",
                target
                    .profile
                    .clone()
                    .unwrap_or_else(|| "Default provider".into()),
            ))
            .when_some(target.region.clone(), |d, region| {
                d.child(line("Region", region))
            });
        if let Some(status) = &panel.status {
            let object = &status.object;
            details = details
                .child(line("Availability", state_label(status.state).into()))
                .child(line(
                    "Whole archive",
                    format!("{} · {}", bytes(object.size), object.storage_class),
                ))
                .when_some(target.selected(), |d, (count, size)| {
                    d.child(line(
                        "Selection",
                        format!("{count} selected · {} uncompressed", bytes(size)),
                    ))
                })
                .when_some(status.expiration(), |d, date| {
                    d.child(line("Expiration", date))
                });
            if status.state == RestoreState::Restoring {
                details = details.child(div().text_color(theme.muted_foreground)
                    .child("S3 is preparing the temporary copy. You can close this window and check again later."));
            }
        }
        if panel.can_submit() {
            let tier_button = |id: &'static str, label: &'static str, tier| {
                Button::new(id)
                    .small()
                    .secondary()
                    .selected(panel.options.tier == tier)
                    .label(label)
                    .on_click(cx.listener(move |this, _, _, cx| this.set_restore_tier(tier, cx)))
            };
            let days = panel.options.days;
            details = details
                .child(h_flex().gap_2().pt_2()
                    .child(div().w(px(104.)).text_color(theme.muted_foreground).child("Retrieval tier"))
                    .child(tier_button("restore-bulk", "Bulk", RestoreTier::Bulk))
                    .child(tier_button("restore-standard", "Standard", RestoreTier::Standard)))
                .child(h_flex().gap_2()
                    .child(div().w(px(104.)).text_color(theme.muted_foreground).child("Keep copy for"))
                    .child(Button::new("restore-less").small().label("−").tooltip("One day less").disabled(days <= 1)
                        .on_click(cx.listener(|this, _, _, cx| this.adjust_restore_days(-1, cx))))
                    .child(div().w(px(58.)).text_center().child(if days == 1 { "1 day".to_owned() } else { format!("{days} days") }))
                    .child(Button::new("restore-more").small().label("+").tooltip("One day more")
                        .on_click(cx.listener(|this, _, _, cx| this.adjust_restore_days(1, cx)))))
                .child(div().mt_1().p_3().rounded_md().bg(theme.background)
                    .child("AWS may charge for retrieving the entire archive and storing the temporary copy. Selecting fewer files only reduces the download."))
                .child(div().text_size(px(11.)).text_color(theme.muted_foreground)
                    .child("The app saves a local bookmark and checks S3 when you reopen it."));
        }
        let actions = h_flex()
            .justify_end()
            .gap_2()
            .child(
                Button::new("restore-close")
                    .small()
                    .label("Close")
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, w, cx| this.close_restore(w, cx))),
            )
            .child(
                Button::new("restore-refresh")
                    .small()
                    .label("Refresh Status")
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| this.refresh_restore(cx))),
            )
            .when(panel.can_submit(), |row| {
                row.child(
                    Button::new("restore-request")
                        .small()
                        .primary()
                        .label("Request Restore")
                        .on_click(cx.listener(|this, _, _, cx| this.request_restore(cx))),
                )
            })
            .when(
                panel.status.as_ref().is_some_and(|s| s.state.available()),
                |row| {
                    row.child(
                        Button::new("restore-open")
                            .small()
                            .primary()
                            .label("Open Archive")
                            .on_click(cx.listener(|this, _, w, cx| this.open_restored(w, cx))),
                    )
                },
            );
        v_flex()
            .absolute()
            .inset_0()
            .occlude()
            .bg(black().opacity(0.15))
            .items_center()
            .justify_center()
            .child(
                v_flex()
                    .id("restore-panel")
                    .w(px(480.))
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
                        h_flex()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(16.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Restore S3 Archive"),
                            )
                            .when(target.file.is_none(), |header| {
                                header.child(
                                    Button::new("restore-edit")
                                        .small()
                                        .ghost()
                                        .label("Edit Location…")
                                        .disabled(busy)
                                        .on_click(
                                            cx.listener(|this, _, w, cx| this.edit_restore(w, cx)),
                                        ),
                                )
                            }),
                    )
                    .child(details)
                    .when_some(panel.busy, |card, label| {
                        card.child(div().id("restore-progress").role(Role::Status).child(label))
                    })
                    .when_some(panel.error.clone(), |card, error| {
                        card.child(div().text_color(theme.danger).child(error))
                    })
                    .when_some(panel.warning.clone(), |card, warning| {
                        card.child(div().text_color(theme.danger).child(warning))
                    })
                    .child(actions),
            )
            .into_any_element()
    }
}
