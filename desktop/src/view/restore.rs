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
        let bookmarks = self
            .restores
            .bookmarks
            .iter()
            .enumerate()
            .map(|(i, entry)| {
                let target = entry.target.clone();
                let forget = target.clone();
                let label = if entry.checking {
                    "Checking S3…"
                } else {
                    entry.state.map(state_label).unwrap_or("Status unavailable")
                };
                let version = target.observed_version().unwrap_or("unversioned");
                h_flex()
                    .gap(px(8.))
                    .pl(px(12.))
                    .pr(px(8.))
                    .py(px(7.))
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
                            .child(caption(format!("{label} · {version}"), cx).truncate()),
                    )
                    .child(
                        button(format!("restore-forget-{i}"), "Forget")
                            .ghost()
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.forget_restore(&forget, cx)),
                            ),
                    )
                    .child(button(format!("restore-review-{i}"), "Check").on_click(
                        cx.listener(move |this, _, w, cx| {
                            this.review_target(target.clone(), w, cx)
                        }),
                    ))
            });
        group("S3 restores", rows(bookmarks, cx), cx).child(
            caption(
                "Forget removes the local bookmark. S3 continues the restore.",
                cx,
            )
            .px(px(2.)),
        )
    }

    /// Restores requested earlier, at the foot of the sidebar.
    pub(super) fn restore_summary(&self, rail: bool, cx: &Context<Self>) -> AnyElement {
        let entries = &self.restores.bookmarks;
        let ready = entries
            .iter()
            .filter(|entry| entry.state.is_some_and(RestoreState::available))
            .count();
        let count = entries.len();
        let open = cx.listener(|this, _: &ClickEvent, w, cx| this.open_s3_panel(w, cx));
        if rail {
            return icon_button("restore-list", IconName::CloudDownload, "View Restores…")
                .size(px(32.))
                .tooltip_placement(Placement::Right)
                .disabled(self.is_locked())
                .on_click(open)
                .into_any_element();
        }
        card(cx)
            .p(px(10.))
            .gap(px(8.))
            .child(
                v_flex()
                    .child(div().font_weight(FontWeight::MEDIUM).child("S3 restores"))
                    .child(caption(format!("{ready} of {count} available"), cx)),
            )
            .child(
                button("restore-list", "View Restores…")
                    .w_full()
                    .disabled(self.is_locked())
                    .on_click(open),
            )
            .into_any_element()
    }

    pub(super) fn restore_panel(&self, max_height: Pixels, cx: &Context<Self>) -> AnyElement {
        let Some(panel) = &self.restores.panel else {
            return div().into_any_element();
        };
        let theme = cx.theme();
        let target = &panel.target;
        let busy = panel.busy.is_some();
        let version = panel
            .status
            .as_ref()
            .and_then(|status| status.object.version_id.as_deref())
            .or_else(|| target.observed_version())
            .unwrap_or(if panel.status.is_some() {
                "Unversioned"
            } else {
                "Current"
            });
        let mut facts = vec![
            property("Archive", target.uri.clone(), cx),
            property("Version", version.to_owned(), cx),
            property(
                "AWS profile",
                target
                    .profile
                    .clone()
                    .unwrap_or_else(|| "Default provider".into()),
                cx,
            ),
        ];
        if let Some(region) = &target.region {
            facts.push(property("Region", region.clone(), cx));
        }
        let mut restoring = false;
        if let Some(status) = &panel.status {
            let object = &status.object;
            restoring = status.state == RestoreState::Restoring;
            facts.push(property("Availability", state_label(status.state), cx));
            facts.push(property(
                "Whole archive",
                format!("{} · {}", bytes(object.size), object.storage_class),
                cx,
            ));
            if let Some((count, size)) = target.selected() {
                facts.push(property(
                    "Selection",
                    format!("{count} selected · {} uncompressed", bytes(size)),
                    cx,
                ));
            }
            if let Some(date) = status.expiration() {
                facts.push(property("Expiration", date, cx));
            }
        }
        let mut body = v_flex().gap(px(14.)).child(rows(facts, cx)).when(restoring, |body| {
            body.child(caption(
                "S3 is preparing the temporary copy. You can close this window and check again later.",
                cx,
            ))
        });
        if panel.can_submit() {
            let tier = |id, label, tier| {
                segment(id, label, panel.options.tier == tier, cx)
                    .on_click(cx.listener(move |this, _, _, cx| this.set_restore_tier(tier, cx)))
            };
            let days = panel.options.days;
            let keep = h_flex()
                .gap(px(4.))
                .child(
                    button("restore-less", "−")
                        .tooltip("One day less")
                        .disabled(days <= 1)
                        .on_click(cx.listener(|this, _, _, cx| this.adjust_restore_days(-1, cx))),
                )
                .child(div().w(px(58.)).text_center().child(if days == 1 {
                    "1 day".to_owned()
                } else {
                    format!("{days} days")
                }))
                .child(
                    button("restore-more", "+")
                        .tooltip("One day more")
                        .on_click(cx.listener(|this, _, _, cx| this.adjust_restore_days(1, cx))),
                );
            body = body
                .child(group(
                    "Restore options",
                    rows(
                        [
                            option(
                                "Retrieval tier",
                                "Bulk costs less. Standard is faster.",
                                segmented(
                                    [
                                        tier("restore-bulk", "Bulk", RestoreTier::Bulk),
                                        tier("restore-standard", "Standard", RestoreTier::Standard),
                                    ],
                                    cx,
                                ),
                                cx,
                            ),
                            option(
                                "Keep copy for",
                                "S3 removes the temporary copy afterwards.",
                                keep,
                                cx,
                            ),
                        ],
                        cx,
                    ),
                    cx,
                ))
                .child(
                    div()
                        .px(px(12.))
                        .py(px(9.))
                        .rounded(px(8.))
                        .bg(theme.warning.opacity(0.1))
                        .text_size(px(12.))
                        .line_height(px(17.))
                        .child("AWS may charge for retrieving the entire archive and storing the temporary copy. Selecting fewer files only reduces the download."),
                )
                .child(caption(
                    "The app saves a local bookmark and checks S3 when you reopen it.",
                    cx,
                ));
        }
        let errors: Vec<_> = [panel.error.clone(), panel.warning.clone()]
            .into_iter()
            .flatten()
            .collect();
        let mut dialog = Dialog::new("restore-panel", "Restore S3 Archive", 500., max_height);
        if !errors.is_empty() {
            dialog = dialog.error(Some(errors.join("\n")));
        }
        if target.file.is_none() {
            dialog = dialog.header(
                button("restore-edit", "Edit Location…")
                    .ghost()
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, w, cx| this.edit_restore(w, cx))),
            );
        }
        if let Some(label) = panel.busy {
            dialog = dialog
                .footer(
                    caption(label, cx)
                        .id("restore-progress")
                        .role(Role::Status)
                        .px(px(6.)),
                )
                .footer(div().flex_1());
        }
        dialog = dialog
            .footer(
                button("restore-close", "Close")
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, w, cx| this.close_restore(w, cx))),
            )
            .footer(
                button("restore-refresh", "Refresh Status")
                    .disabled(busy)
                    .on_click(cx.listener(|this, _, _, cx| this.refresh_restore(cx))),
            );
        if panel.can_submit() {
            dialog = dialog.footer(
                button("restore-request", "Request Restore")
                    .primary()
                    .on_click(cx.listener(|this, _, _, cx| this.request_restore(cx))),
            );
        }
        if panel.status.as_ref().is_some_and(|s| s.state.available()) {
            dialog = dialog.footer(
                button("restore-open", "Open Archive")
                    .primary()
                    .on_click(cx.listener(|this, _, w, cx| this.open_restored(w, cx))),
            );
        }
        dialog.body(body, cx)
    }
}
