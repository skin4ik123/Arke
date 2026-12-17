//! Renaming a desktop item in place, as on the shell's desktop: the label turns into a box with
//! the name as the shell edits it (no extension while extensions are hidden; shown, the part
//! before it is selected). Enter or a click elsewhere renames through the shell, which keeps a
//! hidden extension and says when a name is taken; Escape leaves the name as it was.

use std::path::Path;

use gpui::{AppContext as _, Context, Entity, Focusable as _, Subscription, Window};

use super::Desk;
use crate::platform::desk as shell_desk;
use crate::text_input::{InputEvent, TextInput};

/// The item being renamed and its box.
pub(super) struct Renaming {
    pub(super) parsing: String,
    pub(super) input: Entity<TextInput>,
    _events: Subscription,
}

/// The most lines the rename box grows to; a longer name scrolls inside it.
const RENAME_MAX_LINES: usize = 8;

impl Desk {
    /// Starts renaming `parsing` (another rename in progress is finished first).
    pub(super) fn start_rename(
        &mut self,
        parsing: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit_rename(window, cx);
        let Some(name) = shell_desk::edit_name(parsing) else {
            return;
        };
        let stem = stem_len(&name, parsing);
        let input = cx.new(|cx| {
            let mut input = TextInput::new("", cx);
            // The whole name on as many lines as it takes, as Windows' box under an icon.
            input.set_wrap(Some(RENAME_MAX_LINES), cx);
            input.set_text(name.clone(), cx);
            input.select_range(0..stem, cx);
            input
        });
        let events =
            cx.subscribe_in(
                &input,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Confirm => this.commit_rename(window, cx),
                    InputEvent::Cancel => this.cancel_rename(window, cx),
                    InputEvent::Changed => {}
                },
            );
        window.focus(&input.focus_handle(cx), cx);
        self.pick.select_only(parsing);
        self.renaming = Some(Renaming {
            parsing: parsing.to_owned(),
            input,
            _events: events,
        });
        cx.notify();
    }

    /// Renames to what the box holds, through the shell, off the UI thread; the desktop is read
    /// again after, with the renamed item selected.
    pub(super) fn commit_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(renaming) = self.renaming.take() else {
            return;
        };
        window.focus(&self.focus, cx);
        cx.notify();
        let new = renaming.input.read(cx).text().trim().to_owned();
        let before = shell_desk::edit_name(&renaming.parsing);
        if new.is_empty() || before.as_deref() == Some(new.as_str()) {
            return;
        }
        let parsing = renaming.parsing;
        // The new name shows at once: the shell's rename returns once Explorer has heard of it,
        // seconds later on a slow PC.
        if let Some(item) = self.layout.items.iter_mut().find(|i| i.parsing == parsing) {
            new.clone_into(&mut item.name);
        }
        let before = parsing.clone();
        let owner = self.me;
        let shown = new.clone();
        let done = cx
            .background_executor()
            .spawn(async move { shell_desk::rename(&parsing, &new, owner) });
        cx.spawn(async move |this, cx| {
            let result = done.await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(renamed) => {
                        if let Some((op, undo)) = super::history::rename_record(&before, &renamed) {
                            this.history.done(op, undo);
                        }
                        this.renamed_coming(&before, &renamed, &shown);
                        this.pick.select_only(&renamed);
                    }
                    Err(err) => log::warn!("desktop: rename failed: {err}"),
                }
                this.reload(cx);
            });
        })
        .detach();
    }

    /// Leaves the name as it was.
    pub(super) fn cancel_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.renaming.take().is_some() {
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    /// The box of the item `parsing` while it is being renamed.
    pub(super) fn rename_box(&self, parsing: &str) -> Option<Entity<TextInput>> {
        self.renaming
            .as_ref()
            .filter(|r| r.parsing == parsing)
            .map(|r| r.input.clone())
    }
}

/// How wide `text` is in the rename box's type (for the box to fit it).
pub(super) fn text_width(window: &gpui::Window, text: &str) -> gpui::Pixels {
    if text.is_empty() {
        return gpui::px(0.);
    }
    let run = gpui::TextRun {
        len: text.len(),
        font: crate::theme::ui_font_at(gpui::FontWeight::NORMAL),
        color: gpui::Hsla::default(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window
        .text_system()
        .shape_line(
            gpui::SharedString::from(text.to_owned()),
            crate::theme::fs_12(),
            &[run],
            None,
        )
        .width
}

/// How much of `name` (the name being edited) is selected at first: the part before the
/// extension when the name shows it (`parsing` is the item's path), else all of it.
fn stem_len(name: &str, parsing: &str) -> usize {
    let shown_ext = Path::new(parsing)
        .extension()
        .and_then(|e| e.to_str())
        .filter(|ext| {
            name.len() > ext.len() + 1
                && name
                    .to_lowercase()
                    .ends_with(&format!(".{}", ext.to_lowercase()))
        });
    match shown_ext {
        Some(ext) => name.len() - ext.len() - 1,
        None => name.len(),
    }
}

#[cfg(test)]
mod tests {
    use super::stem_len;

    #[test]
    fn the_part_before_a_shown_extension_is_selected() {
        assert_eq!(
            stem_len("Report.docx", r"C:\Users\a\Desktop\Report.docx"),
            6
        );
        assert_eq!(stem_len("Report", r"C:\Users\a\Desktop\Report.docx"), 6);
        assert_eq!(stem_len("Projects", r"C:\Users\a\Desktop\Projects"), 8);
        assert_eq!(
            stem_len("Recycle Bin", "::{645FF040-5081-101B-9F08-00AA002F954E}"),
            11
        );
        assert_eq!(stem_len(".gitignore", r"C:\x\.gitignore"), 10);
    }
}
