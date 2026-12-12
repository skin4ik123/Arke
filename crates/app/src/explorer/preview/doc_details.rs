//! A file's own details in the preview pane, editable as in File Explorer's Details pane: title,
//! authors, tags, comments and the rating (`arke_core::doc_props`). They are read through the
//! shell after the preview (Windows: the property system, in the thumbnail host) and written back
//! the same way: a click on a value edits it, Enter or leaving the box saves it, Esc puts it
//! back; a click on a star rates the file (on the lit last star, clears the rating).

use std::path::Path;
use std::sync::Arc;

use arke_core::Entry;
use arke_core::doc_props::{DocEdit, DocField, DocProps};
use arke_core::filetype::{FileKind, known_kind};
use gpui::{
    AnyElement, ClickEvent, Context, Entity, Focusable as _, Subscription, Window, div, prelude::*,
};
use rust_i18n::t;

use super::Preview;
use super::pane::PreviewPane;
use crate::a11y::A11yExt as _;
use crate::shell::Shell;
use crate::text_input::{InputEvent, TextInput};
use crate::theme;

/// A field being edited.
pub(crate) struct DocEditing {
    field: DocField,
    input: Entity<TextInput>,
    /// The file it is of, and the preview's read: another item shown drops it unsaved.
    path: std::path::PathBuf,
    generation: u64,
    _events: Subscription,
}

/// The editable details of the file previewed, for the kinds Windows keeps them for (documents,
/// pictures, music, videos); `None` for others, files that aren't here (cloud placeholders,
/// servers) and types without a property handler. Background thread.
pub(super) fn doc_props_of(shell: &dyn Shell, path: &Path, entry: &Entry) -> Option<DocProps> {
    let kinds = matches!(
        known_kind(path, entry),
        FileKind::Document
            | FileKind::Spreadsheet
            | FileKind::Presentation
            | FileKind::Image
            | FileKind::Audio
            | FileKind::Video
    );
    if !kinds
        || entry.is_dir_like()
        || entry.is_cloud_placeholder()
        || entry.size == 0
        || arke_core::remote::is_remote(path)
    {
        return None;
    }
    shell.doc_props(path).ok().flatten()
}

fn label(field: DocField) -> String {
    match field {
        DocField::Title => t!("doc.title"),
        DocField::Authors => t!("doc.authors"),
        DocField::Tags => t!("doc.tags"),
        DocField::Comments => t!("doc.comments"),
        DocField::Rating => t!("doc.rating"),
    }
    .into_owned()
}

impl PreviewPane {
    /// The editable details of the previewed file arrived (or came back after a save).
    pub(in crate::explorer) fn handle_preview_doc_props(
        &mut self,
        generation: u64,
        props: DocProps,
        cx: &mut Context<Self>,
    ) {
        if generation != self.previewer.generation {
            return;
        }
        self.previewer.doc = Some((generation, props));
        cx.notify();
    }

    /// The editable details of the file previewed, once read.
    fn doc_shown(&self) -> Option<&DocProps> {
        self.previewer
            .doc
            .as_ref()
            .filter(|(generation, _)| *generation == self.previewer.generation)
            .map(|(_, props)| props)
    }

    /// The details section under the pane's other details: each field that has a value or can
    /// take one.
    pub(super) fn doc_section(
        &self,
        preview: &Preview,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let props = self.doc_shown()?.clone();
        let fields: Vec<DocField> = DocField::ALL
            .into_iter()
            .filter(|f| props.writable(*f) || !props.text(*f).is_empty())
            .collect();
        if fields.is_empty() {
            return None;
        }
        let label_w = theme::scaled_px(96.);
        let rows = fields.into_iter().map(|field| {
            let value: AnyElement = if field == DocField::Rating {
                Self::stars(&props, preview, cx)
            } else if let Some(editing) = self
                .doc_edit
                .as_ref()
                .filter(|e| e.field == field && e.generation == self.previewer.generation)
            {
                div()
                    .flex_1()
                    .child(editing.input.clone())
                    .into_any_element()
            } else {
                Self::doc_value(&props, field, cx)
            };
            div()
                .flex()
                .items_start()
                .gap(theme::s_12())
                .child(
                    div()
                        .w(label_w)
                        .flex_none()
                        .text_color(theme::text_subtle())
                        .child(label(field)),
                )
                .child(div().flex_1().min_w_0().child(value))
        });
        Some(
            div()
                .id("pane-doc-details")
                .mt(theme::s_12())
                .pt(theme::s_12())
                .border_t_1()
                .border_color(theme::line())
                .flex()
                .flex_col()
                .gap(theme::s_6())
                .text_size(theme::fs_12())
                .children(rows)
                .when_some(
                    self.doc_error
                        .as_ref()
                        .filter(|(generation, _)| *generation == self.previewer.generation)
                        .map(|(_, err)| err.clone()),
                    |d, err| {
                        d.child(
                            div()
                                .id("pane-doc-error")
                                .text_color(theme::danger())
                                .a11y_live(gpui::Role::Alert, err.clone())
                                .child(err),
                        )
                    },
                )
                .into_any_element(),
        )
    }

    /// A field's value: shown as text, a click edits it where the file can take it.
    fn doc_value(props: &DocProps, field: DocField, cx: &mut Context<Self>) -> AnyElement {
        let text = props.text(field);
        let writable = props.writable(field);
        let shown = if text.is_empty() {
            t!("doc.add").into_owned()
        } else {
            text
        };
        div()
            .id(("pane-doc-value", field as usize))
            .min_w_0()
            .text_color(if props.text(field).is_empty() {
                theme::text_subtle()
            } else {
                theme::text_muted()
            })
            .when(writable, |d| {
                d.cursor_text()
                    .rounded(theme::r_4())
                    .hover(|s| s.bg(theme::wash()).text_color(theme::text()))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.edit_doc_field(field, window, cx);
                    }))
            })
            .child(shown)
            .into_any_element()
    }

    /// The rating as five stars; where the file can take it, a click on a star rates it (on the
    /// last lit one, clears it).
    fn stars(props: &DocProps, preview: &Preview, cx: &mut Context<Self>) -> AnyElement {
        let lit = props.rating.unwrap_or(0);
        let writable = props.writable(DocField::Rating);
        let path = preview.path.clone();
        div()
            .id("pane-doc-stars")
            .flex()
            .gap(theme::s_2())
            .a11y(gpui::Role::Group, t!("doc.stars", count = lit).into_owned())
            .children((1..=5u8).map(|n| {
                let path = path.clone();
                div()
                    .id(("pane-doc-star", usize::from(n)))
                    .text_color(if n <= lit {
                        theme::signal()
                    } else {
                        theme::text_subtle()
                    })
                    .child(if n <= lit { "★" } else { "☆" })
                    .when(writable, |d| {
                        d.cursor_pointer().on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                let stars = if n == lit { 0 } else { n };
                                this.save_doc_field(
                                    path.clone(),
                                    DocEdit {
                                        field: DocField::Rating,
                                        value: stars.to_string(),
                                    },
                                    cx,
                                );
                            },
                        ))
                    })
            }))
            .into_any_element()
    }

    /// Starts editing `field` in a box holding its value.
    fn edit_doc_field(&mut self, field: DocField, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(props), Some(preview)) = (self.doc_shown(), self.preview.as_ref()) else {
            return;
        };
        let text = props.text(field);
        let path = preview.path.clone();
        let generation = self.previewer.generation;
        let input = cx.new(|cx| {
            let mut input = TextInput::new("", cx);
            input.set_text(text.clone(), cx);
            input.select_range(0..text.len(), cx);
            input
        });
        let events =
            cx.subscribe_in(
                &input,
                window,
                move |this, _, event: &InputEvent, _, cx| match event {
                    InputEvent::Confirm => this.commit_doc_edit(cx),
                    InputEvent::Cancel => {
                        this.doc_edit = None;
                        cx.notify();
                    }
                    InputEvent::Changed => {}
                },
            );
        window.focus(&input.focus_handle(cx), cx);
        // Leaving the box saves it, as the Details pane does.
        let blur = cx.on_blur(&input.focus_handle(cx), window, |this, _, cx| {
            this.commit_doc_edit(cx);
        });
        self.doc_edit = Some(DocEditing {
            field,
            input,
            path,
            generation,
            _events: events,
        });
        self.doc_blur = Some(blur);
        self.doc_error = None;
        cx.notify();
    }

    /// Saves the field being edited, if it changed.
    fn commit_doc_edit(&mut self, cx: &mut Context<Self>) {
        self.doc_blur = None;
        let Some(editing) = self.doc_edit.take() else {
            return;
        };
        cx.notify();
        // Another item is shown now: what was typed for the one before isn't written anywhere.
        if editing.generation != self.previewer.generation {
            return;
        }
        let value = editing.input.read(cx).text().to_owned();
        let Some(props) = self.doc_shown() else {
            return;
        };
        let unchanged = if editing.field.is_list() {
            arke_core::doc_props::split_list(&value)
                == arke_core::doc_props::split_list(&props.text(editing.field))
        } else {
            value.trim() == props.text(editing.field)
        };
        if unchanged {
            return;
        }
        let path = editing.path;
        self.save_doc_field(
            path,
            DocEdit {
                field: editing.field,
                value,
            },
            cx,
        );
    }

    /// Writes `edit` into the file off the UI thread; what the file has then is shown.
    fn save_doc_field(&mut self, path: std::path::PathBuf, edit: DocEdit, cx: &mut Context<Self>) {
        let shell = Arc::clone(&self.services.shell);
        let generation = self.previewer.generation;
        let saved = cx
            .background_executor()
            .spawn(async move { shell.set_doc_prop(&path, &edit) });
        cx.spawn(async move |this, cx| {
            let saved = saved.await;
            let _ = this.update(cx, |this, cx| {
                match saved {
                    Ok(Some(props)) => {
                        this.doc_error = None;
                        this.handle_preview_doc_props(generation, props, cx);
                    }
                    Ok(None) => this.doc_error = None,
                    Err(err) => {
                        log::warn!("details not saved: {err:?}");
                        this.doc_error = Some((generation, t!("doc.not_saved").into()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}
