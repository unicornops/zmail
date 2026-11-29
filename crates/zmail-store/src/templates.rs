//! Message templates (canned replies, #138).
//!
//! A template is a name, an optional subject and a plain-text body, the
//! same plain text compose writes. Templates live in `message_templates`
//! in this store, so they are encrypted at rest with the rest of it (ADR
//! 0005) and belong to this device: nothing syncs them to a server.
//!
//! Names are unique without regard to case, so a picker that lists them by
//! name never shows two the same. The store trims the name and the subject
//! and keeps the subject to one line; the body is kept as written.
//!
//! Both frontends use them through `zmail_actions::templates`, which
//! checks a form before it reaches the store and works out what inserting
//! one changes in a draft.

use anyhow::{Context as _, Result, bail};
use rusqlite::{OptionalExtension as _, params};

use crate::LocalStore;

/// Stubbed until the implementation lands.
const STUB: bool = true;

pub(crate) const TEMPLATES_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS message_templates (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL COLLATE NOCASE UNIQUE,
    subject TEXT NOT NULL DEFAULT '',
    body TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP,
    updated_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
);
"#;

/// A stored template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageTemplate {
    /// The template's id.
    pub id: i64,
    /// What the template is called: what the pickers list.
    pub name: String,
    /// The subject a message gets when it has none yet; empty for none.
    pub subject: String,
    /// The plain text the template puts in a message.
    pub body: String,
}

/// What a template is made of, to create or change one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TemplateFields {
    /// The name. Trimmed; must not be empty or another template's.
    pub name: String,
    /// The subject. Trimmed, and kept to one line.
    pub subject: String,
    /// The body, kept as written.
    pub body: String,
}

impl TemplateFields {
    /// The fields as the store keeps them: the name trimmed, the subject
    /// trimmed with its line breaks as spaces.
    fn normalised(&self) -> (String, String) {
        let name = self.name.trim().to_owned();
        let subject = self
            .subject
            .split(['\r', '\n'])
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        (name, subject)
    }
}

impl LocalStore {
    /// Every template, by name (without regard to case).
    pub fn list_templates(&self) -> Result<Vec<MessageTemplate>> {
        if STUB {
            return Ok(Vec::new());
        }
        let conn = self.connection()?;
        let mut statement = conn.prepare(
            "SELECT id, name, subject, body FROM message_templates \
             ORDER BY name COLLATE NOCASE, id",
        )?;
        let rows = statement.query_map([], template_from_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .context("failed to load the templates")
    }

    /// The template `template_id`, if it exists.
    pub fn template(&self, template_id: i64) -> Result<Option<MessageTemplate>> {
        if STUB {
            return Ok(None);
        }
        self.connection()?
            .query_row(
                "SELECT id, name, subject, body FROM message_templates WHERE id = ?1",
                params![template_id],
                template_from_row,
            )
            .optional()
            .context("failed to load the template")
    }

    /// Stores a new template and returns its id. Refuses an empty name and
    /// one another template has.
    pub fn create_template(&self, fields: &TemplateFields) -> Result<i64> {
        if STUB {
            bail!("templates are not stored yet");
        }
        let (name, subject) = fields.normalised();
        let conn = self.connection()?;
        check_name(&conn, &name, None)?;
        conn.execute(
            "INSERT INTO message_templates(name, subject, body) VALUES (?1, ?2, ?3)",
            params![name, subject, fields.body],
        )
        .context("failed to store the template")?;
        Ok(conn.last_insert_rowid())
    }

    /// Changes template `template_id`: its name (renaming it), subject and
    /// body. Refuses an empty name, one another template has, and a
    /// template that no longer exists.
    pub fn update_template(&self, template_id: i64, fields: &TemplateFields) -> Result<()> {
        if STUB {
            bail!("templates are not stored yet");
        }
        let (name, subject) = fields.normalised();
        let conn = self.connection()?;
        check_name(&conn, &name, Some(template_id))?;
        let changed = conn
            .execute(
                "UPDATE message_templates \
                 SET name = ?2, subject = ?3, body = ?4, updated_at = CURRENT_TIMESTAMP \
                 WHERE id = ?1",
                params![template_id, name, subject, fields.body],
            )
            .context("failed to store the template")?;
        if changed == 0 {
            bail!("This template no longer exists.");
        }
        Ok(())
    }

    /// Deletes template `template_id`. Returns whether there was one.
    pub fn delete_template(&self, template_id: i64) -> Result<bool> {
        if STUB {
            return Ok(false);
        }
        let deleted = self
            .connection()?
            .execute(
                "DELETE FROM message_templates WHERE id = ?1",
                params![template_id],
            )
            .context("failed to delete the template")?;
        Ok(deleted > 0)
    }
}

fn template_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MessageTemplate> {
    Ok(MessageTemplate {
        id: row.get(0)?,
        name: row.get(1)?,
        subject: row.get(2)?,
        body: row.get(3)?,
    })
}

/// Refuses an empty `name`, and one a template other than `editing` has.
fn check_name(conn: &rusqlite::Connection, name: &str, editing: Option<i64>) -> Result<()> {
    if name.is_empty() {
        bail!("A template needs a name.");
    }
    let taken = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM message_templates \
             WHERE name = ?1 COLLATE NOCASE AND id IS NOT ?2)",
            params![name, editing],
            |row| row.get::<_, bool>(0),
        )
        .context("failed to check the template's name")?;
    if taken {
        bail!("Another template is already called {name}.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{MessageTemplate, TemplateFields};
    use crate::LocalStore;

    fn fields(name: &str, subject: &str, body: &str) -> TemplateFields {
        TemplateFields {
            name: name.to_owned(),
            subject: subject.to_owned(),
            body: body.to_owned(),
        }
    }

    fn names(store: &LocalStore) -> Vec<String> {
        store
            .list_templates()
            .expect("the templates load")
            .into_iter()
            .map(|template| template.name)
            .collect()
    }

    #[test]
    fn templates_are_created_listed_by_name_and_read_back() {
        let store = LocalStore::open_ephemeral().expect("store should open");
        assert!(store.list_templates().expect("the list loads").is_empty());

        let thanks = store
            .create_template(&fields(
                "  Thanks  ",
                "  Thank you\r\n for your order ",
                "Thanks for your order.\n\nSam\n",
            ))
            .expect("the template stores");
        store
            .create_template(&fields("away", "", "I'm away until Monday."))
            .expect("the template stores");
        store
            .create_template(&fields("Directions", "How to find us", "Take the 46A."))
            .expect("the template stores");

        assert_eq!(
            names(&store),
            ["away", "Directions", "Thanks"],
            "by name, without regard to case"
        );
        assert_eq!(
            store.template(thanks).expect("the template loads"),
            Some(MessageTemplate {
                id: thanks,
                name: "Thanks".to_owned(),
                subject: "Thank you for your order".to_owned(),
                body: "Thanks for your order.\n\nSam\n".to_owned(),
            }),
            "the name and subject are trimmed, the subject kept to one line, \
             the body kept as written"
        );
        assert_eq!(
            store.template(thanks + 100).expect("the lookup works"),
            None
        );
    }

    #[test]
    fn a_template_needs_a_name_of_its_own() {
        let store = LocalStore::open_ephemeral().expect("store should open");
        let thanks = store
            .create_template(&fields("Thanks", "", "Thanks!"))
            .expect("the template stores");
        let away = store
            .create_template(&fields("Away", "", "Away."))
            .expect("the template stores");

        let error = store
            .create_template(&fields("   ", "", "Text"))
            .expect_err("an empty name is refused");
        assert_eq!(error.to_string(), "A template needs a name.");
        let error = store
            .create_template(&fields(" THANKS ", "", "Text"))
            .expect_err("a name another template has is refused");
        assert_eq!(
            error.to_string(),
            "Another template is already called THANKS."
        );
        let error = store
            .update_template(away, &fields("thanks", "", "Away."))
            .expect_err("renaming onto another template is refused");
        assert_eq!(
            error.to_string(),
            "Another template is already called thanks."
        );

        store
            .update_template(thanks, &fields("THANKS", "", "Thanks!"))
            .expect("a template keeps its own name in another case");
        assert_eq!(names(&store), ["Away", "THANKS"]);
    }

    #[test]
    fn templates_are_renamed_edited_and_deleted() {
        let store = LocalStore::open_ephemeral().expect("store should open");
        let id = store
            .create_template(&fields("Thanks", "Thanks", "Thanks!"))
            .expect("the template stores");

        store
            .update_template(id, &fields("Thank you", "", "Many thanks,\nSam"))
            .expect("the template changes");
        assert_eq!(
            store.template(id).expect("the template loads"),
            Some(MessageTemplate {
                id,
                name: "Thank you".to_owned(),
                subject: String::new(),
                body: "Many thanks,\nSam".to_owned(),
            })
        );

        assert!(store.delete_template(id).expect("the template deletes"));
        assert!(
            !store.delete_template(id).expect("deleting again works"),
            "nothing left to delete"
        );
        assert!(store.list_templates().expect("the list loads").is_empty());
        let error = store
            .update_template(id, &fields("Thanks", "", "Thanks!"))
            .expect_err("a deleted template can't change");
        assert_eq!(error.to_string(), "This template no longer exists.");
    }

    #[test]
    fn templates_stay_when_an_account_goes() {
        let store = LocalStore::open_ephemeral().expect("store should open");
        let account_id = store
            .create_demo_account(zmail_core::ProtocolKind::Imap)
            .expect("account should be created");
        store
            .create_template(&fields("Thanks", "", "Thanks!"))
            .expect("the template stores");
        store
            .delete_account(account_id)
            .expect("the account is removed");
        assert_eq!(names(&store), ["Thanks"], "templates belong to the device");
    }
}
