//! Templates (canned replies, #138), for both frontends: the form's
//! fields, labels and checks, what inserting a template changes in a
//! draft, what Save as Template keeps of one, and the wording.
//!
//! Templates are stored in the encrypted store, on this device only
//! (`zmail_store::MessageTemplate`). Inserting one:
//!
//! - replaces the body when the body is empty or only spaces, and
//!   otherwise goes in at the cursor, over any selected text;
//! - sets the subject only when the draft has none and the template has
//!   one, so a reply keeps its `Re:` subject.
//!
//! There are no placeholders: a template's text goes in as written.

use std::ops::Range;

use zmail_store::{MessageTemplate, TemplateFields};

/// Stubbed until the implementation lands.
const STUB: bool = true;

/// A field of the template form.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TemplateField {
    /// What the template is called.
    Name,
    /// The subject it gives a message that has none.
    Subject,
    /// The text it puts in a message.
    Body,
}

impl TemplateField {
    /// Every field, in form order.
    pub const ALL: [TemplateField; 3] = [Self::Name, Self::Subject, Self::Body];

    /// The field's label.
    pub fn label(self) -> &'static str {
        match self {
            Self::Name => "Name",
            Self::Subject => "Subject",
            Self::Body => "Text",
        }
    }

    /// What the empty field shows.
    pub fn placeholder(self) -> &'static str {
        match self {
            Self::Name => "For example, Thanks for your order",
            Self::Subject => "Optional: used when a message has no subject",
            Self::Body => "The text the template puts in a message",
        }
    }
}

/// What the template list says when there are none.
pub const NO_TEMPLATES: &str = "No templates yet. Add one here, or choose Save as Template \
     while writing a message.";
/// What Insert Template says when there are none.
pub const NO_TEMPLATES_TO_INSERT: &str = "No templates yet. Choose Save as Template while \
     writing a message, or add one in Settings, Templates.";
/// Where templates are kept, for the Settings section and the docs.
pub const STORED_ON_THIS_DEVICE: &str = "Templates are kept on this device, in Zmail's \
     encrypted store. Inserting one puts its text at the cursor, or fills an empty message, \
     and gives a message with no subject the template's subject.";

/// The problems with `fields`, field by field, before they are stored:
/// a name is needed and must not be another template's (`existing`, less
/// the one being edited), and a template needs a subject or some text.
pub fn validate(
    fields: &TemplateFields,
    existing: &[MessageTemplate],
    editing: Option<i64>,
) -> Vec<(TemplateField, String)> {
    let mut errors = Vec::new();
    if STUB {
        return errors;
    }
    let name = fields.name.trim();
    if name.is_empty() {
        errors.push((TemplateField::Name, "Give the template a name.".to_owned()));
    } else if existing.iter().any(|template| {
        Some(template.id) != editing && template.name.trim().to_lowercase() == name.to_lowercase()
    }) {
        errors.push((
            TemplateField::Name,
            format!("Another template is already called {name}."),
        ));
    }
    if fields.subject.trim().is_empty() && fields.body.trim().is_empty() {
        errors.push((
            TemplateField::Body,
            "Write the text the template puts in a message.".to_owned(),
        ));
    }
    errors
}

/// What inserting a template does to a draft's text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Insertion {
    /// The byte range of the body to replace with [`Insertion::text`].
    pub replace: Range<usize>,
    /// The template's text.
    pub text: String,
    /// The subject to set, when the draft has none and the template has
    /// one.
    pub subject: Option<String>,
}

impl Insertion {
    /// Where the cursor goes afterwards: just after the inserted text.
    pub fn cursor(&self) -> usize {
        self.replace.start + self.text.len()
    }

    /// `body` with the template's text in it.
    pub fn apply_to(&self, body: &str) -> String {
        let mut text = body.to_owned();
        text.replace_range(self.replace.clone(), &self.text);
        text
    }
}

/// What inserting `template` into a draft with `subject` and `body`, whose
/// selection (or cursor, an empty range) is `selection` in bytes, changes.
/// An empty body is replaced; otherwise the text goes over the selection.
pub fn insertion(
    template: &MessageTemplate,
    subject: &str,
    body: &str,
    selection: Range<usize>,
) -> Insertion {
    if STUB {
        return Insertion {
            replace: 0..0,
            text: String::new(),
            subject: None,
        };
    }
    let replace = if body.trim().is_empty() {
        0..body.len()
    } else {
        let end = floor_boundary(body, selection.end.min(body.len()));
        let start = floor_boundary(body, selection.start.min(end));
        start..end
    };
    let subject = (subject.trim().is_empty() && !template.subject.trim().is_empty())
        .then(|| template.subject.trim().to_owned());
    Insertion {
        replace,
        text: template.body.clone(),
        subject,
    }
}

/// `index`, or the nearest character boundary of `text` before it.
fn floor_boundary(text: &str, mut index: usize) -> usize {
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// Save as Template: what a draft's `subject` and `body` give a new
/// template. The subject loses any `Re:` or `Fwd:`, and also names the
/// template; the body loses the message a reply quotes or a forward
/// carries (as [`crate::reply`] writes them) and the identity's
/// `signature` at its end, so inserting the template later does not
/// repeat them.
pub fn from_draft(subject: &str, body: &str, signature: &str) -> TemplateFields {
    if STUB {
        return TemplateFields::default();
    }
    let subject = strip_reply_prefixes(subject);
    let mut text = without_started_quote(body).trim_end();
    let signature = signature.trim();
    if !signature.is_empty()
        && let Some(rest) = text.strip_suffix(signature)
    {
        text = rest.trim_end();
    }
    let text = text.trim_start_matches(['\n', '\r']);
    TemplateFields {
        name: subject.clone(),
        subject,
        body: text.to_owned(),
    }
}

/// `subject` without the `Re:`, `Fwd:` and `Fw:` prefixes in front of it.
fn strip_reply_prefixes(subject: &str) -> String {
    let mut rest = subject.trim();
    loop {
        let lower = rest.to_ascii_lowercase();
        let Some(prefix) = ["re:", "fwd:", "fw:"]
            .into_iter()
            .find(|prefix| lower.starts_with(prefix))
        else {
            return rest.to_owned();
        };
        rest = rest[prefix.len()..].trim_start();
    }
}

/// The line a forward's copy of the message starts with.
const FORWARD_MARKER: &str = "---------- Forwarded message ----------";

/// `body` before the message it quotes or forwards: a forward's
/// "Forwarded message" block, or a reply's "On …, … wrote:" line followed
/// only by `>` lines and blank ones to the end.
fn without_started_quote(body: &str) -> &str {
    let mut offset = 0;
    let mut lines = Vec::new();
    for line in body.split('\n') {
        lines.push((offset, line.trim_end_matches('\r')));
        offset += line.len() + 1;
    }
    if let Some((start, _)) = lines.iter().find(|(_, line)| line.trim() == FORWARD_MARKER) {
        return &body[..*start];
    }
    for (index, (start, line)) in lines.iter().enumerate() {
        let line = line.trim();
        let quotes_follow = lines[index + 1..]
            .iter()
            .all(|(_, rest)| rest.trim().is_empty() || rest.trim_start().starts_with('>'));
        let any_quote = lines[index + 1..]
            .iter()
            .any(|(_, rest)| rest.trim_start().starts_with('>'));
        if line.starts_with("On ") && line.ends_with("wrote:") && quotes_follow && any_quote {
            return &body[..*start];
        }
    }
    body
}

/// What the frontends say once a template changed.
pub mod messages {
    /// After a new template is stored.
    pub fn added(name: &str) -> String {
        format!("Template {name} saved.")
    }

    /// After a template is changed.
    pub fn saved(name: &str) -> String {
        format!("Template {name} updated.")
    }

    /// After a template is deleted.
    pub fn deleted(name: &str) -> String {
        format!("Template {name} deleted.")
    }

    /// The delete confirmation's title.
    pub fn delete_title(name: &str) -> String {
        format!("Delete the template {name}?")
    }

    /// The delete confirmation's text.
    pub const DELETE_TEXT: &str =
        "It is removed from this device. Messages already written with it keep their text.";
}

#[cfg(test)]
mod tests {
    use zmail_store::{MessageTemplate, TemplateFields};

    use super::{Insertion, TemplateField, from_draft, insertion, validate};

    fn template(id: i64, name: &str, subject: &str, body: &str) -> MessageTemplate {
        MessageTemplate {
            id,
            name: name.to_owned(),
            subject: subject.to_owned(),
            body: body.to_owned(),
        }
    }

    fn fields(name: &str, subject: &str, body: &str) -> TemplateFields {
        TemplateFields {
            name: name.to_owned(),
            subject: subject.to_owned(),
            body: body.to_owned(),
        }
    }

    #[test]
    fn an_empty_body_is_replaced_and_an_empty_subject_filled() {
        let thanks = template(1, "Thanks", "Your order", "Thanks for your order.");
        let change = insertion(&thanks, "  ", " \n\n ", 2..2);
        assert_eq!(
            change,
            Insertion {
                replace: 0..4,
                text: "Thanks for your order.".to_owned(),
                subject: Some("Your order".to_owned()),
            }
        );
        assert_eq!(change.apply_to(" \n\n "), "Thanks for your order.");
        assert_eq!(change.cursor(), "Thanks for your order.".len());
    }

    #[test]
    fn text_goes_in_at_the_cursor_over_the_selection_and_keeps_the_subject() {
        let thanks = template(1, "Thanks", "Your order", "Thanks!");
        let body = "Hi Kai,\n\n\n\nOn Mon, Kai wrote:\n> Hello";
        let change = insertion(&thanks, "Re: Hello", body, 9..9);
        assert_eq!(change.replace, 9..9);
        assert_eq!(change.subject, None, "the draft's subject stays");
        assert_eq!(
            change.apply_to(body),
            "Hi Kai,\n\nThanks!\n\nOn Mon, Kai wrote:\n> Hello"
        );
        assert_eq!(change.cursor(), 16);

        let selected = insertion(&thanks, "", "Hi Kai, words here", 8..13);
        assert_eq!(
            selected.apply_to("Hi Kai, words here"),
            "Hi Kai, Thanks! here"
        );
        assert_eq!(
            selected.subject.as_deref(),
            Some("Your order"),
            "an empty subject takes the template's"
        );
    }

    #[test]
    fn a_template_without_a_subject_leaves_the_subject_alone() {
        let plain = template(1, "Plain", "  ", "Text");
        assert_eq!(insertion(&plain, "", "", 0..0).subject, None);
    }

    #[test]
    fn a_cursor_past_the_end_or_inside_a_character_is_kept_in_the_text() {
        let thanks = template(1, "Thanks", "", "!");
        assert_eq!(insertion(&thanks, "", "Café", 40..40).replace, 5..5);
        // Byte 4 is inside the two-byte é.
        assert_eq!(insertion(&thanks, "", "Café", 4..4).replace, 3..3);
    }

    #[test]
    fn the_form_needs_a_name_of_its_own_and_some_text() {
        let existing = [
            template(1, "Thanks", "", "Thanks!"),
            template(2, "Away", "", "Away."),
        ];
        assert_eq!(
            validate(&fields("Directions", "", "Take the 46A."), &existing, None),
            []
        );
        assert_eq!(
            validate(&fields("  ", "", "  "), &existing, None),
            [
                (TemplateField::Name, "Give the template a name.".to_owned()),
                (
                    TemplateField::Body,
                    "Write the text the template puts in a message.".to_owned()
                ),
            ]
        );
        assert_eq!(
            validate(&fields(" thanks ", "Subject only", ""), &existing, None),
            [(
                TemplateField::Name,
                "Another template is already called thanks.".to_owned()
            )],
            "a subject alone is enough text"
        );
        assert_eq!(
            validate(&fields("THANKS", "", "Thanks!"), &existing, Some(1)),
            [],
            "a template keeps its own name"
        );
    }

    #[test]
    fn save_as_template_leaves_out_the_quote_the_signature_and_reply_prefixes() {
        let reply = "Thanks, that works.\n\nRegards,\nSam\n\nOn Mon 2 Mar 2026, Kai <kai@example.test> wrote:\n> Does Thursday suit?\n>\n> Kai\n";
        assert_eq!(
            from_draft("Re: RE: Thursday", reply, "Regards,\nSam"),
            fields("Thursday", "Thursday", "Thanks, that works.")
        );

        let forward =
            "\n\nSee below.\n\n---------- Forwarded message ----------\nFrom: Kai\n\nHello";
        assert_eq!(
            from_draft("Fwd: Plans", forward, ""),
            fields("Plans", "Plans", "See below.")
        );

        // A line that only looks like an attribution stays.
        let own = "On Monday I wrote:\nthe plan.";
        assert_eq!(from_draft("", own, ""), fields("", "", own));
    }
}
