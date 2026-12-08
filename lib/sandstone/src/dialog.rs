// SPDX-License-Identifier: MPL-2.0
// Copyright (C) 2026 Christopher Cameron-Dow

//! Dialogs: a message, a question with buttons, or a line of text to type, each in a `Dialog`
//! window over the app's main window (note 0023, section 5; 1.3's `wm_dialog` and
//! `wm_message` in `classic/kernel/dialog.c`).
//!
//! An app makes one with [`Dialog`] and shows it with [`Context::show`](crate::Context::show);
//! sandstone owns its window and widgets, and sends the app the message of the button the user
//! chose. Enter chooses the default button, Escape (or the window's close button) the cancel
//! button.

use crate::Length;
use crate::element::Element;
use crate::element::Identify;
use crate::event::Role;
use crate::theme::Theme;
use crate::widget::{Button, Column, Label, Row, Space, Stretch, TextField};
use alloc::boxed::Box;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

/// A button of a dialog.
pub(crate) struct DialogButton<M> {
    pub label: String,
    /// What it sends (none: it only closes the dialog).
    pub message: Option<M>,
    pub role: Option<Role>,
    /// For a dialog with a line to type: this button sends the text.
    pub submits: bool,
}

/// A dialog's line of text to type, and what sends it.
pub(crate) struct DialogInput<M> {
    pub value: String,
    pub submit: Box<dyn Fn(String) -> M>,
}

/// A dialog, as the app describes it.
pub struct Dialog<M> {
    pub(crate) title: String,
    pub(crate) heading: Option<String>,
    pub(crate) message: String,
    pub(crate) buttons: Vec<DialogButton<M>>,
    pub(crate) input: Option<DialogInput<M>>,
}

/// What the user did in a dialog: the dialog's own messages, which sandstone turns into the
/// app's.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    /// Button `n` was chosen.
    Button(usize),
    /// The line to type changed.
    Text(String),
}

impl<M> Dialog<M> {
    fn new(title: &str, message: &str) -> Dialog<M> {
        Dialog {
            title: title.to_string(),
            heading: None,
            message: message.to_string(),
            buttons: Vec::new(),
            input: None,
        }
    }

    /// A message with an OK button, which only closes it.
    pub fn message(title: &str, message: &str) -> Dialog<M> {
        let mut d = Dialog::new(title, message);
        d.buttons.push(DialogButton {
            label: "OK".to_string(),
            message: None,
            role: Some(Role::Default),
            submits: false,
        });
        d
    }

    /// A question: give it buttons with [`Dialog::button`], [`Dialog::default_button`] and
    /// [`Dialog::cancel_button`].
    pub fn question(title: &str, message: &str) -> Dialog<M> {
        Dialog::new(title, message)
    }

    /// The question every app asks when a save meets a file someone else changed since it was
    /// read (docs/design/0035-files-that-change.md, section 4), so they all ask it the same way:
    /// **Overwrite** (keep mine, replacing theirs), **Reload** (take theirs, losing mine), **Save
    /// a copy** (keep both: mine goes to a new file; Enter chooses this, the one that loses
    /// nothing), or Cancel, which only closes the dialog and leaves everything as it was.
    /// `name` is the file's name.
    pub fn changed(title: &str, name: &str, overwrite: M, reload: M, copy: M) -> Dialog<M> {
        let message = format!(
            "{name} was changed by something else since you opened it. Overwrite it with your \
             text, reload it and lose your changes, or save yours as a copy?"
        );
        let mut d = Dialog::new(title, &message)
            .heading(&format!("{name} has changed"))
            .button("Overwrite", overwrite)
            .button("Reload", reload)
            .default_button("Save a copy…", copy);
        d.buttons.push(DialogButton {
            label: "Cancel".to_string(),
            message: None,
            role: Some(Role::Cancel),
            submits: false,
        });
        d
    }

    /// A line of text to type, starting as `initial` (selected, so typing replaces it), with
    /// OK, which sends `submit(text)`, and Cancel, which only closes it. `'static`: the
    /// function may not borrow anything, since the dialog outlives the `update` that made it.
    pub fn input(
        title: &str,
        prompt: &str,
        initial: &str,
        submit: impl Fn(String) -> M + 'static,
    ) -> Dialog<M> {
        let mut d = Dialog::new(title, prompt);
        d.input = Some(DialogInput { value: initial.to_string(), submit: Box::new(submit) });
        d.buttons.push(DialogButton {
            label: "Cancel".to_string(),
            message: None,
            role: Some(Role::Cancel),
            submits: false,
        });
        d.buttons.push(DialogButton {
            label: "OK".to_string(),
            message: None,
            role: Some(Role::Default),
            submits: true,
        });
        d
    }

    /// A heading over the message, in the theme's heading style.
    pub fn heading(mut self, heading: &str) -> Dialog<M> {
        self.heading = Some(heading.to_string());
        self
    }

    /// Adds a button that sends `message`. Buttons appear left to right in the order added.
    pub fn button(self, label: &str, message: M) -> Dialog<M> {
        self.add(label, Some(message), None)
    }

    /// Adds the button Enter chooses.
    pub fn default_button(self, label: &str, message: M) -> Dialog<M> {
        self.add(label, Some(message), Some(Role::Default))
    }

    /// Adds the button Escape (and closing the window) chooses.
    pub fn cancel_button(self, label: &str, message: M) -> Dialog<M> {
        self.add(label, Some(message), Some(Role::Cancel))
    }

    fn add(mut self, label: &str, message: Option<M>, role: Option<Role>) -> Dialog<M> {
        self.buttons.push(DialogButton { label: label.to_string(), message, role, submits: false });
        self
    }

    /// Puts other words on the buttons Enter and Escape choose (the ones made by [`Dialog::input`]
    /// and [`Dialog::message`] say "OK" and "Cancel"): 1.3's New file dialog says "Make it".
    /// A label that is `None` is left as it was.
    pub fn button_labels(mut self, default: Option<&str>, cancel: Option<&str>) -> Dialog<M> {
        for b in &mut self.buttons {
            match (b.role, default, cancel) {
                (Some(Role::Default), Some(label), _) | (Some(Role::Cancel), _, Some(label)) => {
                    b.label = label.to_string();
                }
                _ => {}
            }
        }
        self
    }

    /// The window's title.
    pub fn title(&self) -> &str {
        &self.title
    }

    /// The button closing the window stands for: the cancel button, if there is one.
    pub(crate) fn cancel(&self) -> Option<usize> {
        self.buttons.iter().position(|b| b.role == Some(Role::Cancel))
    }

    /// What choosing button `n` sends the app, if anything.
    pub(crate) fn answer(&self, n: usize) -> Option<M>
    where
        M: Clone,
    {
        let b = self.buttons.get(n)?;
        if b.submits {
            return self.input.as_ref().map(|i| (i.submit)(i.value.clone()));
        }
        b.message.clone()
    }
}

/// The ids of the line to type and of the default button: the one that has the focus when
/// the dialog opens, so that typing goes to the line and Enter presses the default button.
pub(crate) const INPUT_ID: &str = "dialog-input";
pub(crate) const DEFAULT_ID: &str = "dialog-default";

/// What has the focus when a dialog opens.
pub(crate) fn first_focus<M>(d: &Dialog<M>) -> &'static str {
    if d.input.is_some() { INPUT_ID } else { DEFAULT_ID }
}

/// How wide a dialog's text may be before it wraps.
const TEXT_WIDTH: i32 = 360;
/// A dialog's buttons, as 1.3's: 96 by 26.
const BUTTON_WIDTH: i32 = 96;
/// The line to type in an input dialog.
const INPUT_WIDTH: i32 = 300;

/// The dialog's window contents.
pub(crate) fn view<'a, M>(d: &'a Dialog<M>, theme: &Theme) -> Element<'a, Answer> {
    let mut column = Column::new().padding(16).spacing(10);
    if let Some(h) = &d.heading {
        column = column.push(Label::new(h).style(theme.heading).colour(theme.strong));
    }
    if !d.message.is_empty() {
        column = column.push(Label::new(&d.message).wrap().max_width(TEXT_WIDTH));
    }
    // The line to type: its text is selected, so typing replaces it. It has no `on_submit`,
    // so Enter goes on to the default button (OK). Its id is what the runtime gives the focus
    // to when the dialog opens.
    if let Some(input) = &d.input {
        column = column.push(
            TextField::new(&input.value)
                .select_all()
                .on_input(Answer::Text)
                .width(Length::Fixed(INPUT_WIDTH))
                .id(INPUT_ID),
        );
    }
    let mut buttons = Row::new().spacing(8).push(Stretch::new());
    for (i, b) in d.buttons.iter().enumerate() {
        let button =
            Button::new(&b.label).on_press(Answer::Button(i)).width(Length::Fixed(BUTTON_WIDTH));
        let button: Element<'a, Answer> = match b.role {
            Some(Role::Default) => button.default().id(DEFAULT_ID),
            Some(Role::Cancel) => button.cancel().into(),
            None => button.into(),
        };
        buttons = buttons.push(button);
    }
    column.push(Space::new(0, 4)).push(buttons.width(Length::Fill)).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn button_labels_rename_the_default_and_cancel_buttons_only() {
        let d: Dialog<u8> =
            Dialog::input("New file", "Name:", "a", |_| 1).button_labels(Some("Make it"), None);
        assert_eq!(d.buttons[0].label, "Cancel");
        assert_eq!(d.buttons[1].label, "Make it");
        // The other words, and a plain button that has neither role.
        let d: Dialog<u8> = Dialog::question("Delete", "Sure?")
            .button("Delete", 1)
            .default_button("Keep it", 2)
            .button_labels(Some("Keep"), Some("Never mind"));
        assert_eq!(d.buttons[0].label, "Delete");
        assert_eq!(d.buttons[1].label, "Keep");
        let d: Dialog<u8> = Dialog::input("t", "m", "", |_| 1).button_labels(None, Some("No"));
        assert_eq!((d.buttons[0].label.as_str(), d.buttons[1].label.as_str()), ("No", "OK"));
    }
}
