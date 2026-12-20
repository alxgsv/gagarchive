use super::*;
use crate::{locations, s3_browser::Folder};

fn list_row(cx: &App) -> Div {
    h_flex()
        .flex_shrink_0()
        .min_h(px(40.))
        .gap(px(8.))
        .pl(px(12.))
        .pr(px(8.))
        .py(px(7.))
        .hover(|row| row.bg(cx.theme().list_hover))
}

fn entry(name: String, hint: String, cx: &App) -> Div {
    v_flex()
        .flex_1()
        .min_w_0()
        .child(div().truncate().text_ellipsis_middle().child(name))
        .child(caption(hint, cx).truncate().text_ellipsis_middle())
}

impl Desktop {
    pub(super) fn saved_button(&self, cx: &Context<Self>) -> Button {
        button("s3-saved", "Saved Locations…")
            .icon(IconName::Bookmark)
            .ghost()
            .disabled(self.busy.is_some())
            .on_click(cx.listener(|this, _, w, cx| this.location_dialog(None, w, cx)))
    }

    pub(super) fn save_button(&self, cx: &Context<Self>) -> Button {
        button("s3-save", "Save…")
            .ghost()
            .disabled(self.busy.is_some())
            .on_click(cx.listener(|this, _, w, cx| this.save_current_location(w, cx)))
    }

    pub(super) fn locations_panel(
        &self,
        dialog: &locations::Dialog,
        height: Pixels,
        cx: &Context<Self>,
    ) -> AnyElement {
        let close = |label: &'static str| {
            button("locations-close", label)
                .on_click(cx.listener(|this, _, w, cx| this.close_locations(w, cx)))
        };
        if let Some(address) = &dialog.saving {
            let name = self.locations.name.read(cx).value();
            let replace = dialog.confirm.as_deref() == Some(name.trim());
            let body = v_flex()
                .gap(px(12.))
                .child(
                    card(cx).child(
                        h_flex()
                            .px(px(12.))
                            .py(px(9.))
                            .child(entry(address.uri.clone(), address.details(), cx)),
                    ),
                )
                .child(
                    field(
                        "location-name",
                        "Name",
                        "Location name",
                        &self.locations.name,
                        false,
                    )
                    .child(
                        caption(
                            "Stores the address and AWS settings locally. Credentials stay with the AWS provider.",
                            cx,
                        )
                        .px(px(2.)),
                    ),
                )
                .when(replace, |body| {
                    body.child(
                        div()
                            .px(px(2.))
                            .text_size(px(12.))
                            .text_color(cx.theme().warning)
                            .child("Replace the existing location with this name?"),
                    )
                });
            return Dialog::new("locations-panel", "Save S3 Location", 460., height)
                .error(dialog.error.clone())
                .footer(close("Cancel"))
                .footer(
                    button("location-save", if replace { "Replace" } else { "Save" })
                        .primary()
                        .on_click(cx.listener(|this, _, w, cx| this.change_location(None, w, cx))),
                )
                .body(body, cx);
        }
        let saved = dialog
            .entries
            .iter()
            .enumerate()
            .map(|(i, (name, address))| {
                let confirm = dialog.confirm.as_ref() == Some(name);
                let remove = name.clone();
                let target = address.clone();
                let forget = format!("forget-location-{i}");
                list_row(cx)
                    .child(
                        entry(name.clone(), address.uri.clone(), cx)
                            .child(caption(address.details(), cx).truncate()),
                    )
                    .child(
                        if confirm {
                            danger_button(forget, "Confirm Forget", cx)
                        } else {
                            button(forget, "Forget").ghost()
                        }
                        .on_click(cx.listener(move |this, _, w, cx| {
                            this.change_location(Some(&remove), w, cx)
                        })),
                    )
                    .child(button(format!("use-location-{i}"), "Use").on_click(
                        cx.listener(move |this, _, w, cx| this.use_location(&target, w, cx)),
                    ))
            });
        let body = v_flex()
            .gap(px(10.))
            .child(caption(
                "Use fills in the current form. Forget removes only the local shortcut.",
                cx,
            ))
            .map(|body| {
                if !dialog.entries.is_empty() {
                    body.child(rows(saved, cx))
                } else if dialog.error.is_none() {
                    body.child(
                        card(cx).child(
                            caption(
                                "No saved locations. Enter a location in Open S3 and choose Save…",
                                cx,
                            )
                            .p(px(12.)),
                        ),
                    )
                } else {
                    body
                }
            });
        Dialog::new("locations-panel", "Saved S3 Locations", 560., height)
            .error(dialog.error.clone())
            .footer(close("Close"))
            .body(body, cx)
    }

    pub(super) fn folder_panel(
        &self,
        folder: &Folder,
        height: Pixels,
        cx: &Context<Self>,
    ) -> AnyElement {
        let theme = cx.theme();
        let panel = self.s3_open.as_ref().unwrap();
        let prefix = folder.address.location().uri;
        let page = &folder.page;
        let highlight = |row: Div, index: usize| {
            row.when(panel.cursor == Some(index), |row| row.bg(theme.list_active))
        };
        let mut list = Vec::new();
        for (i, key) in page.folders.iter().enumerate() {
            let child = folder.child(key);
            list.push(
                highlight(list_row(cx), i)
                    .child(
                        Icon::new(IconName::Folder)
                            .with_size(px(16.))
                            .text_color(theme.info),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_ellipsis_middle()
                            .child(key[prefix.key().len()..].to_owned()),
                    )
                    .child(
                        button(format!("s3-folder-{i}"), "Browse").on_click(cx.listener(
                            move |this, _, w, cx| {
                                this.list_folder(child.clone(), Vec::new(), w, cx)
                            },
                        )),
                    ),
            );
        }
        for (i, object) in page.objects.iter().enumerate() {
            let target = folder.child(&object.key);
            let restore = target.clone();
            let save = target.clone();
            let name = object.key[prefix.key().len()..].to_owned();
            let index = name.to_ascii_lowercase().ends_with(".ggi");
            let kind = if index { "Index" } else { "Archive" };
            list.push(
                highlight(list_row(cx), page.folders.len() + i)
                    .child(
                        Icon::new(if index {
                            IconName::FileText
                        } else {
                            IconName::Archive
                        })
                        .with_size(px(16.))
                        .text_color(theme.muted_foreground),
                    )
                    .child(entry(
                        name,
                        format!("{kind} · {} · {}", bytes(object.size), object.storage_class),
                        cx,
                    ))
                    .child(
                        button(format!("s3-bookmark-{i}"), "Save…")
                            .ghost()
                            .on_click(cx.listener(move |this, _, w, cx| {
                                this.location_dialog(Some(save.clone()), w, cx)
                            })),
                    )
                    .when(object.key.ends_with(".gga"), |row| {
                        row.child(button(format!("s3-review-{i}"), "Restore…").on_click(
                            cx.listener(move |this, _, w, cx| {
                                this.open_listed(&restore, true, w, cx)
                            }),
                        ))
                    })
                    .when(!panel.restore_index, |row| {
                        row.child(
                            button(format!("s3-object-{i}"), "Open").on_click(cx.listener(
                                move |this, _, w, cx| this.open_listed(&target, false, w, cx),
                            )),
                        )
                    }),
            );
        }
        if list.is_empty() {
            list.push(h_flex().p(px(12.)).child(caption(
                "No folders, .gga archives or .ggi indexes on this page.",
                cx,
            )));
        }
        let parent = folder.parent();
        let body = v_flex()
            .gap(px(10.))
            .child(
                h_flex()
                    .gap(px(8.))
                    .child(
                        icon_button("s3-up", IconName::ArrowUp, "Up")
                            .disabled(parent.is_none())
                            .on_click(cx.listener(move |this, _, w, cx| {
                                if let Some(parent) = &parent {
                                    this.list_folder(parent.clone(), Vec::new(), w, cx);
                                }
                            })),
                    )
                    .child(entry(
                        folder.address.uri.clone(),
                        folder.address.details(),
                        cx,
                    ))
                    .child(
                        button("s3-refresh", "Refresh")
                            .on_click(cx.listener(|this, _, w, cx| this.browse_page(0, w, cx))),
                    ),
            )
            .child(
                div().relative().child(
                    rows(Vec::new(), cx).child(
                        v_flex()
                            .id("s3-folder-list")
                            .max_h(height - px(250.))
                            .overflow_y_scroll()
                            .track_scroll(&panel.scroll)
                            .children(list.into_iter().enumerate().map(|(i, row)| {
                                row.when(i > 0, |row| {
                                    row.border_t_1().border_color(theme.border)
                                })
                            }))
                            .vertical_scrollbar(&panel.scroll),
                    ),
                ),
            )
            .child(
                caption(
                    if panel.restore_index {
                        "Choose Restore… on the matching archive to review your selection."
                    } else {
                        "Open a .ggi to browse without reading the archive. Restore… checks availability."
                    },
                    cx,
                )
                .px(px(2.)),
            );
        Dialog::new("folder-panel", "Browse S3", 600., height)
            .header(self.saved_button(cx))
            .header(self.save_button(cx))
            .header(
                button("s3-edit", "Edit Location…")
                    .ghost()
                    .on_click(cx.listener(|this, _, w, cx| this.edit_folder(w, cx))),
            )
            .error(panel.error.clone())
            .footer(
                button("s3-previous", "Previous")
                    .disabled(folder.history.is_empty())
                    .on_click(cx.listener(|this, _, w, cx| this.browse_page(-1, w, cx))),
            )
            .footer(caption(format!("Page {}", folder.history.len() + 1), cx))
            .footer(
                button("s3-next", "Next")
                    .disabled(page.next.is_none())
                    .on_click(cx.listener(|this, _, w, cx| this.browse_page(1, w, cx))),
            )
            .footer(div().flex_1())
            .footer(
                button("s3-close", "Close")
                    .on_click(cx.listener(|this, _, w, cx| this.close_s3_panel(w, cx))),
            )
            .body(body, cx)
    }
}
