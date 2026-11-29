//! Drawing the automatic reply form on Change (`crate::auto_reply`): a
//! heading, the switch, a labelled row per field with its problem under
//! it, then the message in its editor below its label, as Compose draws
//! the message text.
//!
//! The editors hold filtered text (`crate::auto_reply` filters what it
//! loads and what is pasted); the account's name is filtered here.

use ratatui::{Frame, layout::Rect, style::Style};
use zmail_security::terminal::sanitize_line;
use zmail_setup::auto_reply::{AutoReplyField, ENABLED_LABEL, HEADING, HTML_NOTE};

use super::Theme;
use crate::{app::App, auto_reply::Focus, text::fit};

/// Width of the labels, `First day: `.
const LABEL_WIDTH: u16 = 11;

pub(super) fn draw_auto_reply_form(app: &mut App, frame: &mut Frame, theme: Theme, body: Rect) {
    let Some(edit) = app.edit.as_mut() else {
        return;
    };
    let heading = format!(
        "{HEADING} for {}",
        sanitize_line(&edit.account.display_name)
    );
    let Some(form) = edit.auto_reply_form.as_mut() else {
        return;
    };
    let width = body.width;
    let full = usize::from(width);
    let bottom = body.y + body.height;
    let mut y = body.y;
    let line = |frame: &mut Frame, y: u16, text: &str, style: Style| {
        frame
            .buffer_mut()
            .set_stringn(body.x, y, fit(text, full, theme.ellipsis()), full, style);
    };
    line(frame, y, &format!("  {heading}"), theme.bold());
    y += 2;
    if y >= bottom {
        return;
    }
    let switch = format!(
        "[{}] {ENABLED_LABEL}   (Space switches)",
        if form.enabled() { "x" } else { " " }
    );
    line(
        frame,
        y,
        &switch,
        if form.focus == Focus::Switch {
            theme.reversed()
        } else {
            Style::new()
        },
    );
    y += 1;
    let field_width = width.saturating_sub(LABEL_WIDTH);
    for field in AutoReplyField::ALL {
        if y >= bottom {
            return;
        }
        let focused = form.focus == Focus::Field(field);
        let label = format!("{:<9}: ", field.label());
        frame.buffer_mut().set_stringn(
            body.x,
            y,
            &label,
            full,
            if focused { theme.bold() } else { Style::new() },
        );
        if field == AutoReplyField::Message {
            y += 1;
            // Room under it for the problem and the note, when there are.
            let reserved = u16::from(form.error(field).is_some())
                + u16::from(form.original.html_body.is_some());
            let height = bottom.saturating_sub(y).saturating_sub(reserved);
            if height > 0 {
                let editor = form.editor_mut(field);
                editor.set_cursor_style(if focused {
                    theme.reversed()
                } else {
                    Style::new()
                });
                frame.render_widget(&*editor, Rect::new(body.x, y, width, height));
                y += height;
            }
        } else {
            let editor = form.editor_mut(field);
            editor.set_cursor_style(if focused {
                theme.reversed()
            } else {
                Style::new()
            });
            if editor.is_empty() && !focused {
                frame.buffer_mut().set_stringn(
                    body.x + LABEL_WIDTH,
                    y,
                    fit(
                        field.placeholder(),
                        usize::from(field_width),
                        theme.ellipsis(),
                    ),
                    usize::from(field_width),
                    theme.faint(),
                );
            } else {
                frame.render_widget(&*editor, Rect::new(body.x + LABEL_WIDTH, y, field_width, 1));
            }
            y += 1;
        }
        if let Some(error) = form.error(field)
            && y < bottom
        {
            let error = format!("{}{error}", " ".repeat(usize::from(LABEL_WIDTH)));
            line(frame, y, &error, theme.flag());
            y += 1;
        }
    }
    if form.original.html_body.is_some() && y < bottom {
        line(frame, y, HTML_NOTE, theme.faint());
    }
}
