use super::*;
use crate::{locations::Dialog, s3_browser::Folder};

fn overlay(card: impl IntoElement) -> AnyElement {
    v_flex()
        .absolute()
        .inset_0()
        .occlude()
        .bg(black().opacity(0.15))
        .items_center()
        .justify_center()
        .child(card)
        .into_any_element()
}

fn card(max_height: Pixels, cx: &App) -> Div {
    v_flex()
        .w(px(580.))
        .max_h(max_height)
        .p_4()
        .gap_3()
        .rounded_lg()
        .shadow_lg()
        .border_1()
        .border_color(cx.theme().border)
        .bg(cx.theme().sidebar)
}

fn caption(message: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_size(px(11.))
        .text_color(cx.theme().muted_foreground)
        .child(message.into())
}

fn title(text: &'static str) -> Div {
    div()
        .flex_1()
        .text_size(px(16.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(text)
}

fn list_row(cx: &App) -> Div {
    h_flex()
        .flex_shrink_0()
        .gap_2()
        .px_2()
        .py_2()
        .border_b_1()
        .border_color(cx.theme().border)
}

fn entry(name: String, hint: String, cx: &App) -> Div {
    v_flex()
        .flex_1()
        .min_w_0()
        .gap_1()
        .child(
            div()
                .text_size(px(13.))
                .truncate()
                .text_ellipsis_middle()
                .child(name),
        )
        .child(caption(hint, cx).truncate().text_ellipsis_middle())
}

impl Desktop {
    pub(super) fn saved_button(&self, cx: &Context<Self>) -> Button {
        Button::new("s3-saved")
            .secondary()
            .small()
            .label("Saved Locations…")
            .disabled(self.busy.is_some())
            .on_click(cx.listener(|this, _, w, cx| this.location_dialog(None, w, cx)))
    }

    pub(super) fn save_button(&self, cx: &Context<Self>) -> Button {
        Button::new("s3-save")
            .secondary()
            .small()
            .label("Save…")
            .disabled(self.busy.is_some())
            .on_click(cx.listener(|this, _, w, cx| this.save_current_location(w, cx)))
    }

    pub(super) fn locations_panel(
        &self,
        dialog: &Dialog,
        height: Pixels,
        cx: &Context<Self>,
    ) -> AnyElement {
        let mut panel = card(height, cx);
        if let Some(address) = &dialog.saving {
            let name = self.locations.name.read(cx).value();
            let replace = dialog.confirm.as_deref() == Some(name.trim());
            panel = panel.child(title("Save S3 Location"))
                .child(div().text_size(px(13.)).truncate().text_ellipsis_middle().child(address.uri.clone()))
                .child(caption(address.details(), cx).truncate())
                .child(Input::new(&self.locations.name).id("location-name").aria_label("Location name").small())
                .child(caption("Stores the address and AWS settings locally. Credentials stay with the AWS provider.", cx))
                .when(replace, |panel| panel.child(div().text_size(px(12.)).child("Replace the existing location with this name?")));
        } else {
            let mut list = v_flex()
                .id("saved-locations")
                .max_h(px(340.))
                .min_h_0()
                .overflow_y_scrollbar()
                .bg(cx.theme().background)
                .rounded_md();
            if dialog.entries.is_empty() && dialog.error.is_none() {
                list = list.child(
                    caption(
                        "No saved locations. Enter a location in Open S3 and choose Save…",
                        cx,
                    )
                    .p_3(),
                );
            }
            for (i, (name, address)) in dialog.entries.iter().enumerate() {
                let confirm = dialog.confirm.as_ref() == Some(name);
                let remove = name.clone();
                let target = address.clone();
                list = list.child(
                    list_row(cx)
                        .child(
                            entry(name.clone(), address.uri.clone(), cx)
                                .child(caption(address.details(), cx).truncate()),
                        )
                        .child(
                            Button::new(format!("forget-location-{i}"))
                                .small()
                                .ghost()
                                .label(if confirm { "Confirm Forget" } else { "Forget" })
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    this.change_location(Some(&remove), w, cx)
                                })),
                        )
                        .child(
                            Button::new(format!("use-location-{i}"))
                                .small()
                                .label("Use")
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    this.use_location(&target, w, cx)
                                })),
                        ),
                );
            }
            panel = panel
                .child(title("Saved S3 Locations"))
                .child(caption(
                    "Use fills in the current form. Forget removes only the local shortcut.",
                    cx,
                ))
                .child(list);
        }
        overlay(
            panel
                .when_some(dialog.error.as_ref(), |card, error| {
                    card.child(
                        div()
                            .text_size(px(12.))
                            .text_color(cx.theme().danger)
                            .child(error.clone()),
                    )
                })
                .child(
                    h_flex()
                        .gap_2()
                        .justify_end()
                        .child(
                            Button::new("locations-close")
                                .small()
                                .label(if dialog.saving.is_some() {
                                    "Cancel"
                                } else {
                                    "Close"
                                })
                                .on_click(
                                    cx.listener(|this, _, w, cx| this.close_locations(w, cx)),
                                ),
                        )
                        .when(dialog.saving.is_some(), |row| {
                            row.child(
                                Button::new("location-save")
                                    .small()
                                    .primary()
                                    .label(
                                        if dialog.confirm.as_deref()
                                            == Some(self.locations.name.read(cx).value().trim())
                                        {
                                            "Replace"
                                        } else {
                                            "Save"
                                        },
                                    )
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        this.change_location(None, w, cx)
                                    })),
                            )
                        }),
                ),
        )
    }

    pub(super) fn folder_panel(
        &self,
        folder: &Folder,
        height: Pixels,
        cx: &Context<Self>,
    ) -> AnyElement {
        let panel = self.s3_open.as_ref().unwrap();
        let prefix = folder.address.location().uri;
        let page = &folder.page;
        let mut list = v_flex()
            .id("s3-folder-list")
            .min_h_0()
            .max_h(px(340.))
            .overflow_y_scroll()
            .track_scroll(&panel.scroll)
            .rounded_md()
            .bg(cx.theme().background);
        for (i, key) in page.folders.iter().enumerate() {
            let child = folder.child(key);
            list = list.child(
                list_row(cx)
                    .when(panel.cursor == Some(i), |row| row.bg(cx.theme().secondary))
                    .child(Icon::new(IconName::Folder).text_color(cx.theme().accent))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_ellipsis_middle()
                            .text_size(px(13.))
                            .child(key[prefix.key().len()..].to_owned()),
                    )
                    .child(
                        Button::new(format!("s3-folder-{i}"))
                            .small()
                            .label("Browse")
                            .on_click(cx.listener(move |this, _, w, cx| {
                                this.list_folder(child.clone(), Vec::new(), w, cx)
                            })),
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
            list = list.child(
                list_row(cx)
                    .when(panel.cursor == Some(page.folders.len() + i), |row| {
                        row.bg(cx.theme().secondary)
                    })
                    .child(Icon::new(IconName::FileText).text_color(cx.theme().muted_foreground))
                    .child(entry(
                        name,
                        format!("{kind} · {} · {}", bytes(object.size), object.storage_class),
                        cx,
                    ))
                    .child(
                        Button::new(format!("s3-bookmark-{i}"))
                            .small()
                            .ghost()
                            .label("Save…")
                            .on_click(cx.listener(move |this, _, w, cx| {
                                this.location_dialog(Some(save.clone()), w, cx)
                            })),
                    )
                    .when(object.key.ends_with(".gga"), |row| {
                        row.child(
                            Button::new(format!("s3-review-{i}"))
                                .small()
                                .label("Restore…")
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    this.open_listed(&restore, true, w, cx)
                                })),
                        )
                    })
                    .when(!panel.restore_index, |row| {
                        row.child(
                            Button::new(format!("s3-object-{i}"))
                                .small()
                                .label("Open")
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    this.open_listed(&target, false, w, cx)
                                })),
                        )
                    }),
            );
        }
        if page.folders.is_empty() && page.objects.is_empty() {
            list = list.child(
                caption(
                    "No folders, .gga archives or .ggi indexes on this page.",
                    cx,
                )
                .p_3(),
            );
        }
        let parent = folder.parent();
        overlay(card(height, cx)
            .child(h_flex().gap_2().child(title("Browse S3"))
                .child(self.saved_button(cx)).child(self.save_button(cx))
                .child(Button::new("s3-edit").small().label("Edit Location…")
                    .on_click(cx.listener(|this, _, w, cx| this.edit_folder(w, cx)))))
            .child(h_flex().gap_2()
                .child(Button::new("s3-up").small().label("Up").disabled(parent.is_none())
                    .on_click(cx.listener(move |this, _, w, cx| {
                        if let Some(parent) = &parent { this.list_folder(parent.clone(), Vec::new(), w, cx); }
                    })))
                .child(entry(folder.address.uri.clone(), folder.address.details(), cx))
                .child(Button::new("s3-refresh").small().label("Refresh")
                    .on_click(cx.listener(|this, _, w, cx| this.browse_page(0, w, cx)))))
            .child(list.vertical_scrollbar(&panel.scroll))
            .when_some(panel.error.as_ref(), |card, error| card.child(div().text_size(px(12.)).text_color(cx.theme().danger).child(error.clone())))
            .child(caption(if panel.restore_index {
                "Choose Restore… on the matching archive to review your selection."
            } else {
                "Open a .ggi to browse without reading the archive. Restore… checks availability."
            }, cx))
            .child(h_flex().gap_2()
                .child(Button::new("s3-previous").small().label("Previous").disabled(folder.history.is_empty())
                    .on_click(cx.listener(|this, _, w, cx| this.browse_page(-1, w, cx))))
                .child(caption(format!("Page {}", folder.history.len() + 1), cx))
                .child(Button::new("s3-next").small().label("Next").disabled(page.next.is_none())
                    .on_click(cx.listener(|this, _, w, cx| this.browse_page(1, w, cx))))
                .child(div().flex_1())
                .child(Button::new("s3-close").small().label("Close")
                    .on_click(cx.listener(|this, _, w, cx| this.close_s3_panel(w, cx))))))
    }
}
