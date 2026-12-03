//! Compiles parsed search queries ([`zmail_core::search`]) into SQL over the
//! local store.
//!
//! Text clauses (`word`, `"phrase"`, `from:`, `to:`, `subject:`) become one
//! FTS5 `MATCH` expression against `search_documents`, one document per
//! thread. User text only ever reaches FTS5 inside a double-quoted string
//! with embedded quotes doubled, so FTS5 operators typed by the user (`OR`,
//! `NEAR`, `*`, `^`, column filters, parentheses) are matched as plain text
//! and never change the expression. State, mailbox and date clauses become
//! SQL conditions with bound parameters. Nothing typed by the user is ever
//! spliced into SQL text.
//!
//! `in:` clauses are matched against the stored mailboxes in Rust, with
//! [`mailbox_matches`] (by full name, last path segment or role), exactly
//! as the server searches choose their mailboxes, and become a condition
//! on the matching mailbox ids.
//!
//! Matching is per thread: `from:alice after:2026-01-01` finds threads that
//! have a message from Alice and a message on or after that day, not
//! necessarily the same message.

use rusqlite::{Connection, types::Value};
use zmail_core::{
    MailboxSelection, SearchScope,
    search::{SearchMailbox, SearchQuery, SearchTerm, SearchText, day_start_unix, mailbox_matches},
    time::{Date, ZonedDateTime},
};

/// A query compiled to SQL. `sql` selects the [`zmail_core::SearchHit`]
/// columns in order; `params` binds its anonymous `?` placeholders.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CompiledSearch {
    pub(crate) sql: String,
    pub(crate) params: Vec<Value>,
}

/// Which threads a compiled query looks at, within its [`SearchScope`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HitSource<'a> {
    /// The local index: every clause is matched locally.
    Local,
    /// The threads the server search recorded for this query text. Free
    /// text is the server's verdict (the local index may lack the bodies),
    /// so only the other clauses are re-checked locally, exactly.
    ServerHits(&'a str),
}

/// A stored mailbox, as an `in:` clause matches it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StoredMailbox {
    pub(crate) id: i64,
    pub(crate) name: String,
    pub(crate) role: Option<String>,
    pub(crate) delimiter: Option<String>,
    pub(crate) parent: Option<String>,
}

impl StoredMailbox {
    fn search_mailbox(&self) -> SearchMailbox<'_> {
        SearchMailbox {
            name: &self.name,
            parent: self.parent.as_deref(),
            delimiter: self.delimiter.as_deref(),
            role: self.role.as_deref(),
        }
    }
}

/// The stored mailboxes `query`'s `in:` clauses are matched against: every
/// account's, or none when the query has no `in:` clause.
pub(crate) fn mailboxes_for(
    conn: &Connection,
    query: &SearchQuery,
) -> rusqlite::Result<Vec<StoredMailbox>> {
    if !query
        .clauses
        .iter()
        .any(|clause| matches!(clause.term, SearchTerm::Mailbox(_)))
    {
        return Ok(Vec::new());
    }
    let mut statement =
        conn.prepare_cached("SELECT id, name, role, delimiter, parent_name FROM mailboxes")?;
    let rows = statement.query_map([], |row| {
        Ok(StoredMailbox {
            id: row.get(0)?,
            name: row.get(1)?,
            role: row.get(2)?,
            delimiter: row.get(3)?,
            parent: row.get(4)?,
        })
    })?;
    rows.collect()
}

/// Compiles `query` for the threads `scope` covers: a folder, one account
/// or every account. `now` supplies today's date and the time zone that
/// `before:`/`after:` day boundaries are taken in.
///
/// An `in:` clause in the query chooses the folder itself, so a folder
/// scope then only keeps the folder's accounts (see [`scope_condition`]).
///
/// `mailboxes` are the stored mailboxes `in:` clauses choose from
/// ([`mailboxes_for`]).
///
/// Returns `None` when no clause is searchable (for example a query of
/// only punctuation), which callers treat as no results.
pub(crate) fn compile_search(
    query: &SearchQuery,
    mailboxes: &[StoredMailbox],
    scope: &SearchScope,
    limit: usize,
    now: &ZonedDateTime,
    source: HitSource<'_>,
) -> Option<CompiledSearch> {
    let today = Date::of(now);
    let zone = now.time_zone();

    let mut include = Vec::new();
    let mut exclude = Vec::new();
    let mut conditions: Vec<String> = Vec::new();
    let mut condition_params: Vec<Value> = Vec::new();

    if let HitSource::ServerHits(query_text) = source {
        // The scope condition keeps only the scope's accounts' hits.
        conditions
            .push("t.id IN (SELECT thread_id FROM server_search_hits WHERE query = ?)".to_owned());
        condition_params.push(Value::Text(query_text.to_owned()));
    }

    for clause in &query.clauses {
        let condition = match &clause.term {
            SearchTerm::Text(_) if matches!(source, HitSource::ServerHits(_)) => None,
            SearchTerm::Text(text) => fts_phrase(text),
            SearchTerm::From(text) => fts_phrase(text).map(|phrase| format!("senders : {phrase}")),
            SearchTerm::To(text) => fts_phrase(text).map(|phrase| format!("recipients : {phrase}")),
            SearchTerm::Subject(text) => {
                fts_phrase(text).map(|phrase| format!("subject : {phrase}"))
            }
            SearchTerm::HasAttachment => {
                push_condition(&mut conditions, clause.negated, "t.has_attachments = 1");
                None
            }
            SearchTerm::Unread => {
                push_condition(&mut conditions, clause.negated, "t.unread_count > 0");
                None
            }
            SearchTerm::Read => {
                push_condition(&mut conditions, clause.negated, "t.unread_count = 0");
                None
            }
            SearchTerm::Flagged => {
                push_condition(&mut conditions, clause.negated, "t.is_flagged = 1");
                None
            }
            SearchTerm::Mailbox(value) => {
                let ids = mailboxes
                    .iter()
                    .filter(|mailbox| mailbox_matches(value, &mailbox.search_mailbox()))
                    .map(|mailbox| Value::Integer(mailbox.id))
                    .collect::<Vec<_>>();
                let condition = if ids.is_empty() {
                    // No such mailbox: nothing is in it.
                    "0 = 1".to_owned()
                } else {
                    format!("t.mailbox_id IN ({})", vec!["?"; ids.len()].join(", "))
                };
                push_condition(&mut conditions, clause.negated, &condition);
                condition_params.extend(ids);
                None
            }
            SearchTerm::Before(spec) | SearchTerm::After(spec) => {
                let operator = if matches!(clause.term, SearchTerm::Before(_)) {
                    "<"
                } else {
                    ">="
                };
                // A boundary off the calendar cannot narrow anything.
                if let Some(boundary) = spec
                    .resolve(today)
                    .and_then(|day| day_start_unix(day, zone))
                {
                    push_condition(
                        &mut conditions,
                        clause.negated,
                        &format!(
                            "EXISTS (SELECT 1 FROM messages dm WHERE dm.thread_id = t.id \
                             AND unixepoch(dm.received_at) {operator} ?)"
                        ),
                    );
                    condition_params.push(Value::Integer(boundary));
                }
                None
            }
        };
        if let Some(expression) = condition {
            if clause.negated {
                exclude.push(expression);
            } else {
                include.push(expression);
            }
        }
    }

    if include.is_empty() && exclude.is_empty() && conditions.is_empty() {
        return None;
    }

    let mut params = Vec::new();
    let mut sql = String::from(
        "SELECT t.mailbox_id, b.name, t.id, t.subject, m.sender, t.participants, t.preview, \
         t.unread_count, t.is_flagged, t.has_attachments, t.latest_message_at, b.account_id\n",
    );
    sql.push_str(&format!(
        "FROM {}\n\
         CROSS JOIN mailboxes b ON b.id = t.mailbox_id\n\
         JOIN messages m ON m.id = t.latest_message_id\n\
         WHERE ",
        threads_table(scope, query)
    ));
    let (scope_condition, scope_params) = scope_condition(scope, query);
    sql.push_str(&scope_condition);
    params.extend(scope_params);
    if !include.is_empty() {
        sql.push_str(
            "\n  AND t.id IN (SELECT rowid FROM search_documents WHERE search_documents MATCH ?)",
        );
        params.push(Value::Text(include.join(" AND ")));
    }
    if !exclude.is_empty() {
        sql.push_str(
            "\n  AND t.id NOT IN (SELECT rowid FROM search_documents WHERE search_documents MATCH ?)",
        );
        params.push(Value::Text(exclude.join(" OR ")));
    }
    for condition in &conditions {
        sql.push_str("\n  AND ");
        sql.push_str(condition);
    }
    params.extend(condition_params);
    sql.push_str("\nORDER BY t.latest_message_at DESC, t.id DESC");
    sql.push_str("\nLIMIT ?");
    params.push(Value::Integer(i64::try_from(limit).unwrap_or(i64::MAX)));

    Some(CompiledSearch { sql, params })
}

/// The threads table as the search reads it, `t`.
///
/// A search in one folder walks the folder's order index newest first
/// and stops at the limit, whatever the query, as the planner chose
/// without statistics. With the planner's statistics (#650) it chose
/// instead to look up every thread the full-text index matched and sort
/// them, which costs about as much for a rare word and far more for the
/// short prefixes the field searches for while the user types: the
/// keystroke's results took a median of 141 ms rather than 18 at 100,000
/// conversations, and 1.5 s rather than 175 ms at a million. So the index
/// is named. Wider scopes are left to the planner, which the statistics
/// only helped (`virtual_folder_scale_tests`).
fn threads_table(scope: &SearchScope, query: &SearchQuery) -> &'static str {
    match scope {
        SearchScope::Folder(MailboxSelection::Mailbox { .. })
            if query.mailbox_clause().is_none() =>
        {
            "threads t INDEXED BY idx_threads_mailbox_order"
        }
        _ => "threads t",
    }
}

/// The `WHERE` condition (on `t`, the threads, and `b`, their mailboxes)
/// that keeps the threads `scope` covers, with its parameters.
///
/// An `in:` clause in the query names the folder itself, so it takes
/// precedence over a folder scope: the search then covers the folder's
/// account (every account, for a virtual folder) and the clause narrows
/// it.
pub(crate) fn scope_condition(scope: &SearchScope, query: &SearchQuery) -> (String, Vec<Value>) {
    let named_folder = query.mailbox_clause().is_some();
    match scope {
        SearchScope::Account(account_id) => (
            "b.account_id = ?".to_owned(),
            vec![Value::Integer(*account_id)],
        ),
        SearchScope::AllAccounts => ("1 = 1".to_owned(), Vec::new()),
        SearchScope::Folder(MailboxSelection::Mailbox { mailbox_id, .. }) if named_folder => (
            "b.account_id = (SELECT account_id FROM mailboxes WHERE id = ?)".to_owned(),
            vec![Value::Integer(*mailbox_id)],
        ),
        SearchScope::Folder(MailboxSelection::Virtual(_)) if named_folder => {
            ("1 = 1".to_owned(), Vec::new())
        }
        // On `t` itself, so the newest-first scan walks the mailbox's
        // order index and stops at the limit; as an `IN` list of the
        // mailbox's threads it read and sorted every match first.
        SearchScope::Folder(MailboxSelection::Mailbox { mailbox_id, .. }) => (
            "t.mailbox_id = ?".to_owned(),
            vec![Value::Integer(*mailbox_id)],
        ),
        SearchScope::Folder(selection) => {
            let (filter, values) = super::selection_filter(selection);
            (
                format!("t.id IN (SELECT threads.id FROM threads WHERE {filter})"),
                values,
            )
        }
    }
}

fn push_condition(conditions: &mut Vec<String>, negated: bool, condition: &str) {
    if negated {
        conditions.push(format!("NOT ({condition})"));
    } else {
        conditions.push(condition.to_owned());
    }
}

/// Quotes user text as an FTS5 string, doubling embedded quotes. Words
/// (unquoted text) match as prefixes; quoted text matches as a phrase.
///
/// Returns `None` for text with no letters or digits: it tokenizes to
/// nothing, so it cannot narrow a search.
pub(crate) fn fts_phrase(text: &SearchText) -> Option<String> {
    if !text.is_searchable() {
        return None;
    }
    let escaped = text.value.replace('"', "\"\"");
    Some(if text.phrase {
        format!("\"{escaped}\"")
    } else {
        format!("\"{escaped}\"*")
    })
}

#[cfg(test)]
mod tests {
    use zmail_core::time::clock_at;

    use super::*;

    fn stored(id: i64, name: &str, role: Option<&str>, delimiter: Option<&str>) -> StoredMailbox {
        StoredMailbox {
            id,
            name: name.to_owned(),
            role: role.map(str::to_owned),
            delimiter: delimiter.map(str::to_owned),
            parent: delimiter
                .and_then(|delimiter| name.rsplit_once(delimiter))
                .map(|(parent, _)| parent.to_owned()),
        }
    }

    /// The fixture's mailboxes, by id.
    fn mailboxes() -> Vec<StoredMailbox> {
        vec![
            stored(1, "INBOX", Some("inbox"), None),
            stored(2, "Bulk", Some("junk"), None),
            stored(3, "Clients/Invoices", None, Some("/")),
            stored(4, "Suppliers/Invoices", None, Some("/")),
            stored(5, "Folders/Work", None, Some("/")),
            stored(6, "INBOX.Archive", None, Some(".")),
        ]
    }

    fn compile(query: &str) -> Option<CompiledSearch> {
        let now = clock_at("2026-03-31T12:00:00Z").expect("valid time");
        compile_search(
            &SearchQuery::parse(query),
            &mailboxes(),
            &SearchScope::Account(7),
            50,
            &now,
            HitSource::Local,
        )
    }

    fn text_params(compiled: &CompiledSearch) -> Vec<String> {
        compiled
            .params
            .iter()
            .filter_map(|value| match value {
                Value::Text(text) => Some(text.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn words_become_prefix_phrases_and_quotes_are_doubled() {
        let compiled = compile("report \"say \"\"hi\"\"\" o\"neil").expect("compiles");
        // The quoted value ends at the first closing quote, so `""hi""`
        // splits into separate clauses; every quote that reaches FTS5 is
        // doubled inside a string.
        let fts = text_params(&compiled)[0].clone();
        assert!(fts.starts_with("\"report\"* AND \"say\""));
        assert!(fts.ends_with("\"o\"\"neil\"*"));
        assert!(compiled.sql.contains("search_documents MATCH ?"));
    }

    #[test]
    fn fts_operators_in_user_text_stay_literal() {
        for hostile in [
            "OR",
            "NEAR(a b)",
            "subject:x",
            "a*",
            "^start",
            "(x",
            "{a b}:c",
            "\"",
            "x\" OR \"y",
        ] {
            let text = SearchText {
                value: hostile.to_owned(),
                phrase: false,
            };
            let Some(phrase) = fts_phrase(&text) else {
                continue;
            };
            // One string token: opens and closes with a quote, and every
            // quote inside is doubled.
            let inner = phrase
                .strip_prefix('"')
                .and_then(|rest| rest.strip_suffix("\"*"))
                .expect("a quoted prefix string");
            assert_eq!(inner.replace("\"\"", ""), hostile.replace('"', ""));
        }
    }

    #[test]
    fn field_operators_use_fts_column_filters() {
        let compiled = compile("from:alice to:\"Bob Jones\" subject:invoice").expect("compiles");
        assert_eq!(
            text_params(&compiled),
            vec![
                "senders : \"alice\"* AND recipients : \"Bob Jones\" AND subject : \"invoice\"*"
                    .to_owned()
            ]
        );
    }

    #[test]
    fn negated_text_is_excluded_through_a_subquery() {
        let compiled = compile("-from:bob -spam").expect("compiles");
        assert!(!compiled.sql.contains("FROM search_documents JOIN"));
        assert!(
            compiled
                .sql
                .contains("NOT IN (SELECT rowid FROM search_documents")
        );
        assert_eq!(
            text_params(&compiled),
            vec!["senders : \"bob\"* OR \"spam\"*".to_owned()]
        );
        assert!(compiled.sql.contains("ORDER BY t.latest_message_at DESC"));
    }

    #[test]
    fn state_operators_become_conditions() {
        let compiled = compile("has:attachment is:unread -is:flagged is:read").expect("compiles");
        assert!(compiled.sql.contains("AND t.has_attachments = 1"));
        assert!(compiled.sql.contains("AND t.unread_count > 0"));
        assert!(compiled.sql.contains("AND NOT (t.is_flagged = 1)"));
        assert!(compiled.sql.contains("AND t.unread_count = 0"));
        // Only the account id and limit are bound.
        assert_eq!(compiled.params.len(), 2);
    }

    fn integer_params(compiled: &CompiledSearch) -> Vec<i64> {
        compiled
            .params
            .iter()
            .filter_map(|value| match value {
                Value::Integer(value) => Some(*value),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn mailbox_values_never_reach_sql() {
        let compiled = compile("in:\"x') OR 1=1 --\" in:spam").expect("compiles");
        assert!(!compiled.sql.contains("1=1"));
        assert!(text_params(&compiled).is_empty());
        // No mailbox is named that, so nothing is in it; `in:spam` is the
        // junk mailbox's id. Then the account and the limit.
        assert!(compiled.sql.contains("AND 0 = 1"));
        assert_eq!(integer_params(&compiled), vec![7, 2, 50]);
    }

    #[test]
    fn mailboxes_are_chosen_by_full_name_last_segment_or_role() {
        let ids = |query: &str| {
            let compiled = compile(query).expect("compiles");
            let ids = integer_params(&compiled);
            // The account first and the limit last.
            ids[1..ids.len() - 1].to_vec()
        };
        assert_eq!(ids("in:invoices"), vec![3, 4]);
        assert_eq!(ids("in:Clients/Invoices"), vec![3]);
        assert_eq!(ids("in:work"), vec![5]);
        assert_eq!(ids("in:Archive"), vec![6]);
        assert_eq!(ids("in:inbox.archive"), vec![6]);
        assert_eq!(ids("in:inbox"), vec![1]);
        assert_eq!(ids("in:spam"), vec![2]);
        let negated = compile("-in:Invoices").expect("compiles");
        assert!(negated.sql.contains("AND NOT (t.mailbox_id IN (?, ?))"));
        assert_eq!(integer_params(&negated), vec![7, 3, 4, 50]);
    }

    #[test]
    fn dates_bind_day_boundaries_in_the_viewer_zone() {
        // Dublin in summer.
        let now = clock_at("2026-06-15T09:00:00+01:00").expect("valid time");
        let compiled = compile_search(
            &SearchQuery::parse("after:2026-06-01 before:7d"),
            &[],
            &SearchScope::Account(1),
            10,
            &now,
            HitSource::Local,
        )
        .expect("compiles");
        let integers = compiled
            .params
            .iter()
            .filter_map(|value| match value {
                Value::Integer(value) => Some(*value),
                _ => None,
            })
            .collect::<Vec<_>>();
        // account, after (2026-06-01T00:00+01:00), before (2026-06-08T00:00+01:00), limit.
        assert_eq!(integers, vec![1, 1_780_268_400, 1_780_873_200, 10]);
        assert!(compiled.sql.contains("unixepoch(dm.received_at) >= ?"));
        assert!(compiled.sql.contains("unixepoch(dm.received_at) < ?"));
    }

    #[test]
    fn placeholders_match_bound_parameters() {
        for query in [
            "word",
            "-word",
            "is:unread",
            "in:inbox from:a -to:b after:1d -before:2026-01-01 \"x y\" has:attachment",
        ] {
            let compiled = compile(query).expect("compiles");
            assert_eq!(
                compiled.sql.matches('?').count(),
                compiled.params.len(),
                "{query}"
            );
        }
    }

    #[test]
    fn unsearchable_queries_compile_to_nothing() {
        assert_eq!(compile(""), None);
        assert_eq!(compile("!!! \"...\" -??"), None);
        // An out-of-range relative date narrows nothing either.
        assert_eq!(compile("after:999999999y"), None);
    }
}

#[cfg(test)]
mod store_tests {
    use zmail_core::time::clock_at;
    use zmail_core::{
        AccountSyncSnapshot, MailboxSnapshot, MessageAttachment, MessageSnapshot, ProtocolKind,
        ThreadSnapshot,
    };

    use crate::LocalStore;

    #[derive(Clone, Copy)]
    struct Mail {
        mailbox: &'static str,
        id: &'static str,
        from: &'static str,
        to: &'static str,
        subject: &'static str,
        body: Option<&'static str>,
        at: &'static str,
        unread: bool,
        flagged: bool,
        attachment: bool,
    }

    const MAIL: &[Mail] = &[
        Mail {
            mailbox: "Inbox",
            id: "budget",
            from: "Alice Smith <alice@example.com>",
            to: "ops@zmail.dev",
            subject: "Quarterly budget review",
            body: Some("Please review the budget spreadsheet before Friday."),
            at: "2026-03-30T09:00:00Z",
            unread: true,
            flagged: false,
            attachment: true,
        },
        Mail {
            mailbox: "Inbox",
            id: "standup",
            from: "Bob Jones <bob@example.com>",
            to: "team@example.com",
            subject: "Standup notes",
            body: Some("Notes: the review of the outage is done. OR NEAR stays literal."),
            at: "2026-03-10T09:00:00Z",
            unread: false,
            flagged: true,
            attachment: false,
        },
        Mail {
            mailbox: "Project X",
            id: "launch",
            from: "Carol <carol@partner.test>",
            to: "Alice Smith <alice@example.com>",
            subject: "Launch plan",
            // Not hydrated: only headers and the preview are indexed.
            body: None,
            at: "2025-12-24T18:30:00+01:00",
            unread: false,
            flagged: false,
            attachment: false,
        },
        Mail {
            mailbox: "Junk",
            id: "prize",
            from: "Prize Desk <win@spam.test>",
            to: "ops@zmail.dev",
            subject: "You won a budget prize",
            body: Some("Click here"),
            at: "2026-03-31T08:00:00Z",
            unread: true,
            flagged: false,
            attachment: false,
        },
    ];

    fn snapshot(mail: &[Mail]) -> AccountSyncSnapshot {
        let mut mailboxes: Vec<MailboxSnapshot> = Vec::new();
        for item in mail {
            let message = MessageSnapshot {
                remote_id: item.id.to_owned(),
                identity_email: "ops@zmail.dev".to_owned(),
                sender: item.from.to_owned(),
                reply_to: None,
                recipients: item.to.to_owned(),
                subject: item.subject.to_owned(),
                body_preview: "Body not downloaded.".to_owned(),
                body_text: item.body.map(str::to_owned),
                sanitized_html: None,
                raw_html: None,
                has_remote_content: false,
                is_read: !item.unread,
                is_flagged: item.flagged,
                received_at: item.at.to_owned(),
                attachments: if item.attachment {
                    vec![MessageAttachment {
                        filename: "budget.xlsx".to_owned(),
                        content_type: "application/octet-stream".to_owned(),
                        size_bytes: 10,
                        storage_path: format!("{}.bin", item.id),
                        content_id: None,
                        inline_only: false,
                    }]
                } else {
                    Vec::new()
                },
                headers: Default::default(),
            };
            let thread = ThreadSnapshot {
                remote_thread_id: item.id.to_owned(),
                subject: item.subject.to_owned(),
                participants: item.from.to_owned(),
                preview: "Body not downloaded.".to_owned(),
                is_flagged: item.flagged,
                has_attachments: item.attachment,
                unread_count: usize::from(item.unread),
                latest_message_at: item.at.to_owned(),
                messages: vec![message],
            };
            match mailboxes
                .iter_mut()
                .find(|mailbox| mailbox.name == item.mailbox)
            {
                Some(mailbox) => mailbox.threads.push(thread),
                None => mailboxes.push(MailboxSnapshot {
                    name: item.mailbox.to_owned(),
                    role: match item.mailbox {
                        "Inbox" => Some("inbox".to_owned()),
                        "Junk" => Some("junk".to_owned()),
                        _ => None,
                    },
                    threads: vec![thread],
                    ..Default::default()
                }),
            }
        }
        AccountSyncSnapshot {
            checkpoint: "search".to_owned(),
            detail: "search fixture".to_owned(),
            identities: None,
            mailboxes,
        }
    }

    fn seeded() -> (LocalStore, i64) {
        let store = LocalStore::open_ephemeral().expect("store should open");
        let account_id = store
            .create_demo_account(ProtocolKind::Imap)
            .expect("account should be created");
        store
            .replace_account_snapshot(account_id, &snapshot(MAIL))
            .expect("snapshot should apply");
        (store, account_id)
    }

    /// Runs a search "now" (2026-03-31 12:00 UTC) and returns the matching
    /// subjects in result order.
    fn search(store: &LocalStore, account_id: i64, query: &str) -> Vec<String> {
        let now = clock_at("2026-03-31T12:00:00Z").expect("valid time");
        let mut subjects = store
            .search_threads_at(account_id, query, 50, &now)
            .unwrap_or_else(|error| panic!("`{query}` should run: {error:#}"))
            .into_iter()
            .map(|hit| hit.subject)
            .collect::<Vec<_>>();
        subjects.sort();
        subjects
    }

    fn index_size(store: &LocalStore) -> (i64, i64) {
        let conn = store.connection().expect("connection should open");
        let documents = conn
            .query_row("SELECT COUNT(*) FROM search_documents", [], |row| {
                row.get(0)
            })
            .expect("documents should count");
        let threads = conn
            .query_row("SELECT COUNT(*) FROM threads", [], |row| row.get(0))
            .expect("threads should count");
        (documents, threads)
    }

    #[test]
    fn words_match_prefixes_across_every_indexed_field() {
        let (store, account) = seeded();
        assert_eq!(
            search(&store, account, "budg"),
            vec!["Quarterly budget review", "You won a budget prize"]
        );
        // Body text of hydrated messages.
        assert_eq!(
            search(&store, account, "spreadsheet"),
            vec!["Quarterly budget review"]
        );
        // Sender addresses.
        assert_eq!(search(&store, account, "partner.test"), vec!["Launch plan"]);
        assert!(search(&store, account, "nothing-matches-this").is_empty());
    }

    #[test]
    fn phrases_match_words_in_order() {
        let (store, account) = seeded();
        assert_eq!(
            search(&store, account, "\"review the budget\""),
            vec!["Quarterly budget review"]
        );
        assert!(search(&store, account, "\"budget the review\"").is_empty());
        // A phrase does not prefix-match its last word.
        assert!(search(&store, account, "\"review the budg\"").is_empty());
    }

    #[test]
    fn field_operators_match_their_own_columns() {
        let (store, account) = seeded();
        assert_eq!(
            search(&store, account, "from:alice"),
            vec!["Quarterly budget review"]
        );
        assert_eq!(search(&store, account, "to:alice"), vec!["Launch plan"]);
        assert_eq!(
            search(&store, account, "from:\"Alice Smith\""),
            vec!["Quarterly budget review"]
        );
        assert_eq!(
            search(&store, account, "subject:budget"),
            vec!["Quarterly budget review", "You won a budget prize"]
        );
        // `review` is in the standup body but not its subject.
        assert_eq!(
            search(&store, account, "subject:review"),
            vec!["Quarterly budget review"]
        );
    }

    #[test]
    fn state_mailbox_and_date_operators_filter_threads() {
        let (store, account) = seeded();
        assert_eq!(
            search(&store, account, "is:unread"),
            vec!["Quarterly budget review", "You won a budget prize"]
        );
        assert_eq!(
            search(&store, account, "is:read"),
            vec!["Launch plan", "Standup notes"]
        );
        assert_eq!(search(&store, account, "is:flagged"), vec!["Standup notes"]);
        assert_eq!(
            search(&store, account, "has:attachment"),
            vec!["Quarterly budget review"]
        );
        assert_eq!(
            search(&store, account, "in:\"project x\""),
            vec!["Launch plan"]
        );
        assert_eq!(
            search(&store, account, "in:INBOX"),
            vec!["Quarterly budget review", "Standup notes"]
        );
        assert_eq!(
            search(&store, account, "in:spam"),
            vec!["You won a budget prize"]
        );
        assert_eq!(
            search(&store, account, "after:2026-03-30"),
            vec!["Quarterly budget review", "You won a budget prize"]
        );
        // 2025-12-24T18:30+01:00 is before 2026-01-01 in any zone.
        assert_eq!(
            search(&store, account, "before:2026-01-01"),
            vec!["Launch plan"]
        );
        // Relative: within the last week of 2026-03-31.
        assert_eq!(
            search(&store, account, "after:7d"),
            vec!["Quarterly budget review", "You won a budget prize"]
        );
        assert_eq!(
            search(&store, account, "before:2w"),
            vec!["Launch plan", "Standup notes"]
        );
    }

    #[test]
    fn day_boundaries_follow_the_viewer_zone() {
        let (store, account) = seeded();
        // 2026-03-30T09:00Z is still 29 March in UTC-10.
        let now = clock_at("2026-03-31T00:00:00-10:00").expect("valid time");
        let hits = store
            .search_threads_at(account, "before:2026-03-30 after:2026-03-29", 10, &now)
            .expect("search should run");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].subject, "Quarterly budget review");
    }

    #[test]
    fn negation_and_combinations() {
        let (store, account) = seeded();
        assert_eq!(
            search(&store, account, "budget -in:junk"),
            vec!["Quarterly budget review"]
        );
        assert_eq!(
            search(&store, account, "-from:alice -from:carol -in:spam"),
            vec!["Standup notes"]
        );
        assert_eq!(
            search(&store, account, "review -\"budget spreadsheet\""),
            vec!["Standup notes"]
        );
        assert_eq!(
            search(&store, account, "-is:unread -is:flagged"),
            vec!["Launch plan"]
        );
        assert_eq!(
            search(
                &store,
                account,
                "budget is:unread has:attachment in:inbox after:1w"
            ),
            vec!["Quarterly budget review"]
        );
    }

    #[test]
    fn fts_syntax_in_queries_is_matched_literally() {
        let (store, account) = seeded();
        // Every query must run without an FTS5 syntax error.
        for hostile in [
            "OR",
            "AND",
            "NOT",
            "NEAR(a b)",
            "\"",
            "*",
            "^",
            "(",
            ")",
            "a:b",
            "{subject}:x",
            "subject:\"",
            "x\"y",
            "-",
            "--",
            "\"OR\"",
            "from:)",
            "in:'",
            "-(\"",
        ] {
            search(&store, account, hostile);
        }
        // `OR` is a word, not an operator: only the standup body has it.
        assert_eq!(search(&store, account, "OR NEAR"), vec!["Standup notes"]);
        assert!(search(&store, account, "budget OR prize").is_empty());
    }

    #[test]
    fn searches_never_cross_accounts() {
        let (store, account) = seeded();
        let other = store
            .create_demo_account(ProtocolKind::Jmap)
            .expect("account should be created");
        assert!(search(&store, other, "budget").is_empty());
        assert!(search(&store, other, "is:unread").is_empty());
        assert_eq!(search(&store, account, "budget").len(), 2);
    }

    /// A second account with a budget mail of its own in its Inbox and Junk.
    fn second_account(store: &LocalStore) -> i64 {
        let other = store
            .create_demo_account(ProtocolKind::Jmap)
            .expect("account should be created");
        let mail = [
            Mail {
                mailbox: "Inbox",
                id: "home-budget",
                from: "Dana <dana@home.test>",
                to: "me@home.test",
                subject: "Holiday budget",
                body: Some("Flights and the budget for August."),
                at: "2026-03-29T09:00:00Z",
                unread: false,
                flagged: true,
                attachment: false,
            },
            Mail {
                mailbox: "Junk",
                id: "home-prize",
                from: "Prize Desk <win@spam.test>",
                to: "me@home.test",
                subject: "Another budget prize",
                body: Some("Click"),
                at: "2026-03-28T09:00:00Z",
                unread: true,
                flagged: false,
                attachment: false,
            },
        ];
        store
            .replace_account_snapshot(other, &snapshot(&mail))
            .expect("snapshot should apply");
        other
    }

    fn search_in(store: &LocalStore, scope: &zmail_core::SearchScope, query: &str) -> Vec<String> {
        let now = clock_at("2026-03-31T12:00:00Z").expect("valid time");
        let mut subjects = store
            .search_threads_in_at(scope, query, 50, &now)
            .unwrap_or_else(|error| panic!("`{query}` should run: {error:#}"))
            .into_iter()
            .map(|hit| hit.subject)
            .collect::<Vec<_>>();
        subjects.sort();
        subjects
    }

    fn mailbox(store: &LocalStore, account_id: i64, name: &str) -> zmail_core::MailboxSelection {
        let mailbox_id = store
            .list_mailboxes(account_id)
            .expect("mailboxes should list")
            .into_iter()
            .find(|mailbox| mailbox.name == name)
            .unwrap_or_else(|| panic!("{name} should exist"))
            .id;
        zmail_core::MailboxSelection::Mailbox {
            account_id,
            mailbox_id,
        }
    }

    #[test]
    fn scopes_search_a_folder_an_account_or_every_account() {
        use zmail_core::{MailboxRole, MailboxSelection, SearchScope, VirtualMailbox};

        let (store, work) = seeded();
        let home = second_account(&store);
        let inbox = SearchScope::Folder(mailbox(&store, work, "Inbox"));

        assert_eq!(
            search_in(&store, &inbox, "budget"),
            ["Quarterly budget review"]
        );
        assert_eq!(
            search_in(&store, &SearchScope::Account(work), "budget"),
            ["Quarterly budget review", "You won a budget prize"]
        );
        assert_eq!(
            search_in(&store, &SearchScope::AllAccounts, "budget"),
            [
                "Another budget prize",
                "Holiday budget",
                "Quarterly budget review",
                "You won a budget prize"
            ]
        );
        // The Unified Inbox is every account's inbox; Flagged is its own
        // virtual folder.
        let unified = SearchScope::Folder(MailboxSelection::Virtual(VirtualMailbox::Unified(
            MailboxRole::Inbox,
        )));
        assert_eq!(
            search_in(&store, &unified, "budget"),
            ["Holiday budget", "Quarterly budget review"]
        );
        let flagged = SearchScope::Folder(MailboxSelection::Virtual(VirtualMailbox::Flagged));
        assert_eq!(
            search_in(&store, &flagged, "budget OR notes"),
            Vec::<String>::new(),
            "every clause must match"
        );
        assert_eq!(search_in(&store, &flagged, "notes"), ["Standup notes"]);
        assert_eq!(search_in(&store, &flagged, "budget"), ["Holiday budget"]);

        // Hits say where they are, so another account's hit can be opened.
        let hits = store
            .search_threads_in(&SearchScope::AllAccounts, "holiday", 10)
            .expect("search should run");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].account_id, home);
        let MailboxSelection::Mailbox { mailbox_id, .. } = mailbox(&store, home, "Inbox") else {
            unreachable!("a stored mailbox")
        };
        assert_eq!(hits[0].mailbox_id, mailbox_id);
    }

    #[test]
    fn an_in_clause_names_the_folder_over_the_scope() {
        use zmail_core::{MailboxRole, MailboxSelection, SearchScope, VirtualMailbox};

        let (store, work) = seeded();
        second_account(&store);
        // In Work's Inbox, `in:junk` searches Work's Junk instead.
        let inbox = SearchScope::Folder(mailbox(&store, work, "Inbox"));
        assert_eq!(
            search_in(&store, &inbox, "budget in:junk"),
            ["You won a budget prize"]
        );
        // In the Unified Inbox, it searches every account's Junk.
        let unified = SearchScope::Folder(MailboxSelection::Virtual(VirtualMailbox::Unified(
            MailboxRole::Inbox,
        )));
        assert_eq!(
            search_in(&store, &unified, "budget in:spam"),
            ["Another budget prize", "You won a budget prize"]
        );
        // A negated `in:` only narrows the folder scope.
        assert_eq!(
            search_in(&store, &inbox, "budget -in:junk"),
            ["Quarterly budget review"]
        );
    }

    /// An account whose mailboxes nest under `delimiter`: each mail's
    /// mailbox is stored under its full path, with its parent, as the
    /// adapters store them.
    fn nested_account(store: &LocalStore, delimiter: &str, mail: &[Mail]) -> i64 {
        let account = store
            .create_demo_account(ProtocolKind::Imap)
            .expect("account should be created");
        let mut snapshot = snapshot(mail);
        for mailbox in &mut snapshot.mailboxes {
            mailbox.delimiter = Some(delimiter.to_owned());
            mailbox.parent = mailbox
                .name
                .rsplit_once(delimiter)
                .map(|(parent, _)| parent.to_owned());
        }
        store
            .replace_account_snapshot(account, &snapshot)
            .expect("snapshot should apply");
        account
    }

    fn mail_in(mailbox: &'static str, id: &'static str, subject: &'static str) -> Mail {
        Mail {
            mailbox,
            id,
            from: "Billing <billing@example.com>",
            to: "ops@zmail.dev",
            subject,
            body: Some("Invoice attached."),
            at: "2026-03-20T09:00:00Z",
            unread: false,
            flagged: false,
            attachment: false,
        }
    }

    #[test]
    fn in_clauses_find_nested_mailboxes_by_their_last_segment() {
        use zmail_core::SearchScope;

        let store = LocalStore::open_ephemeral().expect("store should open");
        // JMAP and Proton paths, joined by `/`.
        let jmap = nested_account(
            &store,
            "/",
            &[
                mail_in("Inbox", "inbox", "Inbox invoice"),
                mail_in("Clients", "clients", "Clients invoice"),
                mail_in("Clients/Invoices", "client", "Client invoice"),
                mail_in("Suppliers/Invoices", "supplier", "Supplier invoice"),
                mail_in("Folders/Work", "work", "Work invoice"),
            ],
        );
        // An IMAP server whose delimiter is `.`.
        let imap = nested_account(
            &store,
            ".",
            &[
                mail_in("INBOX", "dotted-inbox", "Dotted inbox invoice"),
                mail_in("INBOX.Invoices", "dotted", "Dotted invoice"),
            ],
        );
        let account = |account_id: i64, query: &str| {
            search_in(&store, &SearchScope::Account(account_id), query)
        };

        // The bare name searches every mailbox of that name.
        assert_eq!(
            account(jmap, "in:Invoices"),
            ["Client invoice", "Supplier invoice"]
        );
        assert_eq!(account(imap, "in:invoices"), ["Dotted invoice"]);
        assert_eq!(
            search_in(&store, &SearchScope::AllAccounts, "invoice in:Invoices"),
            ["Client invoice", "Dotted invoice", "Supplier invoice"]
        );
        // The full path searches only that mailbox.
        assert_eq!(account(jmap, "in:clients/invoices"), ["Client invoice"]);
        assert_eq!(account(imap, "in:INBOX.Invoices"), ["Dotted invoice"]);
        // A parent's name is the parent only.
        assert_eq!(account(jmap, "in:Clients"), ["Clients invoice"]);
        // Proton's `Folders/Work` by its folder name.
        assert_eq!(account(jmap, "in:work"), ["Work invoice"]);
        // Negated, every mailbox of the name is left out.
        assert_eq!(
            account(jmap, "invoice -in:Invoices"),
            ["Clients invoice", "Inbox invoice", "Work invoice"]
        );
        assert_eq!(
            account(jmap, "invoice -in:Clients/Invoices"),
            [
                "Clients invoice",
                "Inbox invoice",
                "Supplier invoice",
                "Work invoice"
            ]
        );
        // Roles are unchanged.
        assert_eq!(
            search_in(&store, &SearchScope::AllAccounts, "in:inbox"),
            ["Dotted inbox invoice", "Inbox invoice"]
        );
        // No such mailbox: nothing, and negated, no narrowing.
        assert!(account(jmap, "in:Nowhere").is_empty());
        assert_eq!(account(imap, "invoice -in:Nowhere").len(), 2);

        // The server hits' local re-check matches `in:` the same way.
        store
            .record_server_search_hits(
                jmap,
                "rocket in:Invoices",
                &[
                    server_hit(Some("Suppliers/Invoices"), "supplier"),
                    server_hit(Some("Folders/Work"), "work"),
                ],
            )
            .expect("hits should record");
        assert_eq!(account(jmap, "rocket in:Invoices"), ["Supplier invoice"]);
    }

    #[test]
    fn server_hits_and_the_fallback_check_follow_the_scope() {
        use zmail_core::SearchScope;

        let (store, work) = seeded();
        let inbox = mailbox(&store, work, "Inbox");
        let project = mailbox(&store, work, "Project X");
        // Every Inbox body is indexed; Project X's launch mail is not.
        assert!(
            !store
                .search_needs_server_in(work, Some(&inbox), "rocket")
                .expect("check")
        );
        assert!(
            store
                .search_needs_server_in(work, Some(&project), "rocket")
                .expect("check")
        );
        store
            .record_server_search_hits(work, "rocket", &[server_hit(Some("Project X"), "launch")])
            .expect("hits should record");
        assert!(search_in(&store, &SearchScope::Folder(inbox), "rocket").is_empty());
        assert_eq!(
            search_in(&store, &SearchScope::Folder(project), "rocket"),
            ["Launch plan"]
        );
        assert_eq!(
            search_in(&store, &SearchScope::AllAccounts, "rocket"),
            ["Launch plan"]
        );
    }

    #[test]
    fn index_follows_moves_deletes_and_resyncs() {
        let (store, account) = seeded();
        assert_eq!(index_size(&store), (4, 4));

        let standup = store
            .search_threads(account, "standup", 1)
            .expect("search should run")[0]
            .thread_id;
        let project = store
            .list_mailboxes(account)
            .expect("mailboxes should load")
            .into_iter()
            .find(|mailbox| mailbox.name == "Project X")
            .expect("project mailbox should exist")
            .id;
        store
            .move_thread(standup, project)
            .expect("move should work");
        assert_eq!(
            search(&store, account, "in:\"Project X\""),
            vec!["Launch plan", "Standup notes"]
        );
        assert_eq!(search(&store, account, "outage"), vec!["Standup notes"]);
        assert_eq!(index_size(&store), (4, 4));

        // A resync without the junk mailbox drops its threads and documents.
        let kept = MAIL
            .iter()
            .filter(|mail| mail.mailbox != "Junk")
            .copied()
            .collect::<Vec<_>>();
        store
            .replace_account_snapshot(account, &snapshot(&kept))
            .expect("resync should apply");
        assert_eq!(index_size(&store), (3, 3));
        assert_eq!(
            search(&store, account, "budget"),
            vec!["Quarterly budget review"]
        );
        assert!(search(&store, account, "prize").is_empty());
    }

    #[test]
    fn index_survives_reopening_and_rebuilds_dirty_threads() {
        let (store, account) = seeded();
        {
            // Simulate an interrupted flush: a dirty thread with no document.
            let conn = store.connection().expect("connection should open");
            conn.execute_batch(
                "DELETE FROM search_documents; \
                 INSERT INTO search_dirty_threads(thread_id) SELECT id FROM threads;",
            )
            .expect("index should reset");
        }
        assert!(search(&store, account, "budget").is_empty());
        let reopened =
            LocalStore::open(store.path(), store.store_key().clone()).expect("store should reopen");
        assert_eq!(index_size(&reopened), (4, 4));
        assert_eq!(search(&reopened, account, "budget").len(), 2);
    }

    #[test]
    fn migration_rebuilds_a_v1_index() {
        let (store, account) = seeded();
        {
            // Roll the schema back to the per-account v1 index.
            let conn = store.connection().expect("connection should open");
            conn.execute_batch(
                r#"
                DROP TRIGGER search_dirty_thread_insert;
                DROP TRIGGER search_dirty_thread_update;
                DROP TRIGGER search_dirty_thread_delete;
                DROP TRIGGER search_dirty_message_insert;
                DROP TRIGGER search_dirty_message_update;
                DROP TRIGGER search_dirty_message_delete;
                DROP TABLE search_dirty_threads;
                DROP TABLE search_documents;
                CREATE VIRTUAL TABLE search_documents USING fts5(
                    account_id UNINDEXED, mailbox_id UNINDEXED, thread_id UNINDEXED,
                    mailbox_name UNINDEXED, subject, participants, preview, body
                );
                DELETE FROM schema_migrations WHERE version = '0014_search_index_v2';
                "#,
            )
            .expect("schema should roll back");
        }
        let reopened = LocalStore::open(store.path(), store.store_key().clone())
            .expect("store should migrate");
        assert_eq!(index_size(&reopened), (4, 4));
        assert_eq!(
            search(&reopened, account, "from:alice"),
            vec!["Quarterly budget review"]
        );
    }

    fn hydrate(store: &LocalStore, message_id: i64, bytes: usize) {
        store
            .hydrate_message_body(
                message_id,
                &zmail_core::HydratedBody {
                    body_text: Some("x".repeat(bytes)),
                    sanitized_html: None,
                    raw_html: None,
                    has_remote_content: false,
                    body_preview: "x".to_owned(),
                    attachments: Vec::new(),
                    headers: Default::default(),
                },
            )
            .expect("hydration should persist");
    }

    fn lazy_mail() -> Vec<Mail> {
        [
            ("m1", "2026-03-01T10:00:00Z"),
            ("m2", "2026-03-02T10:00:00Z"),
            ("m3", "2026-03-03T10:00:00Z"),
            ("m4", "2026-03-04T10:00:00Z"),
        ]
        .into_iter()
        .map(|(id, at)| Mail {
            mailbox: "Inbox",
            id,
            from: "a@example.com",
            to: "ops@zmail.dev",
            subject: id,
            body: None,
            at,
            unread: true,
            flagged: false,
            attachment: false,
        })
        .collect()
    }

    fn queue(store: &LocalStore, account: i64, budget: Option<u64>) -> Vec<String> {
        store
            .index_candidates(account, 10, budget)
            .expect("queue should load")
            .into_iter()
            .map(|candidate| candidate.remote_id)
            .collect()
    }

    #[test]
    fn body_texts_come_back_for_the_threads_asked() {
        let store = LocalStore::open_ephemeral().expect("store should open");
        let account = store
            .create_demo_account(ProtocolKind::Imap)
            .expect("account should be created");
        store
            .replace_account_snapshot(account, &snapshot(MAIL))
            .expect("snapshot should apply");
        let hits = store
            .search_threads(account, "budget", 10)
            .expect("search should run");
        let ids = hits.iter().map(|hit| hit.thread_id).collect::<Vec<_>>();
        assert!(!ids.is_empty());
        let texts = store.thread_body_texts(&ids).expect("bodies should load");
        let budget = hits
            .iter()
            .find(|hit| hit.subject == "Quarterly budget review")
            .expect("the budget thread matches");
        assert!(texts.contains(&(
            budget.thread_id,
            "Please review the budget spreadsheet before Friday.".to_owned()
        )));
        // Only the threads asked for, and never a missing body.
        assert!(texts.iter().all(|(thread, _)| ids.contains(thread)));
        assert!(
            store
                .thread_body_texts(&[])
                .expect("nothing to load")
                .is_empty()
        );
    }

    #[test]
    fn indexing_queue_is_newest_first_and_skips_failures() {
        let store = LocalStore::open_ephemeral().expect("store should open");
        let account = store
            .create_demo_account(ProtocolKind::Imap)
            .expect("account should be created");
        store
            .replace_account_snapshot(account, &snapshot(&lazy_mail()))
            .expect("snapshot should apply");
        assert_eq!(queue(&store, account, None), vec!["m4", "m3", "m2", "m1"]);

        let candidates = store
            .index_candidates(account, 10, None)
            .expect("queue should load");
        hydrate(&store, candidates[0].message_id, 10);
        // Transient failures retry until the limit; permanent ones skip at once.
        for _ in 0..crate::MAX_BODY_FETCH_FAILURES {
            assert!(queue(&store, account, None).contains(&"m3".to_owned()));
            store
                .record_body_fetch_failure(candidates[1].message_id, false)
                .expect("failure should record");
        }
        store
            .record_body_fetch_failure(candidates[2].message_id, true)
            .expect("failure should record");
        assert_eq!(queue(&store, account, None), vec!["m1"]);
        assert_eq!(
            store
                .index_candidates(account, 0, None)
                .expect("queue")
                .len(),
            0
        );

        let progress = store.index_progress(account).expect("progress should load");
        assert_eq!(
            progress,
            zmail_core::IndexProgress {
                messages: 4,
                indexed: 1,
                skipped: 2,
            }
        );
        assert_eq!(progress.pending(), 1);

        // Hydrated bodies make their threads searchable.
        assert_eq!(search(&store, account, "xxxxx"), vec!["m4"]);
    }

    #[test]
    fn a_full_budget_only_admits_mail_newer_than_the_oldest_body() {
        let store = LocalStore::open_ephemeral().expect("store should open");
        let account = store
            .create_demo_account(ProtocolKind::Imap)
            .expect("account should be created");
        store
            .replace_account_snapshot(account, &snapshot(&lazy_mail()))
            .expect("snapshot should apply");
        let by_id = store
            .index_candidates(account, 10, None)
            .expect("queue should load")
            .into_iter()
            .map(|candidate| (candidate.remote_id, candidate.message_id))
            .collect::<std::collections::HashMap<_, _>>();

        // m2 is stored and fills the budget: only m3 and m4 may displace it.
        hydrate(&store, by_id["m2"], 100);
        assert_eq!(queue(&store, account, Some(100)), vec!["m4", "m3"]);
        // Below the budget everything is admitted.
        assert_eq!(queue(&store, account, Some(1_000)), vec!["m4", "m3", "m1"]);

        // Fetching m4 and evicting back to the budget drops m2, the oldest.
        hydrate(&store, by_id["m4"], 100);
        store
            .evict_account_blobs(account, 100)
            .expect("eviction should run");
        assert!(!store.message_has_body(by_id["m2"]).expect("check"));
        assert!(store.message_has_body(by_id["m4"]).expect("check"));
        // m4 is now the oldest (and only) body, so nothing older is fetched
        // again and the queue settles instead of churning.
        assert!(queue(&store, account, Some(100)).is_empty());
    }

    fn server_hit(mailbox: Option<&str>, remote_id: &str) -> zmail_core::ServerHitRef {
        zmail_core::ServerHitRef {
            mailbox_name: mailbox.map(str::to_owned),
            remote_id: remote_id.to_owned(),
        }
    }

    #[test]
    fn server_hits_join_local_results_marked_and_filtered() {
        let (store, account) = seeded();
        assert!(store.search_needs_server(account, "rocket").expect("check"));
        assert!(
            !store
                .search_needs_server(account, "from:alice is:unread")
                .expect("check")
        );
        assert!(search(&store, account, "rocket").is_empty());

        // The server found `rocket` in the unhydrated launch body; `nope`
        // is mail the store has not synced yet.
        let unknown = store
            .record_server_search_hits(
                account,
                " rocket ",
                &[
                    server_hit(Some("Project X"), "launch"),
                    server_hit(Some("Inbox"), "launch"),
                    server_hit(None, "nope"),
                ],
            )
            .expect("hits should record");
        assert_eq!(
            unknown,
            vec![
                server_hit(Some("Inbox"), "launch"),
                server_hit(None, "nope")
            ]
        );
        let hits = store
            .search_threads(account, "rocket", 10)
            .expect("search should run");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].subject, "Launch plan");
        assert!(hits[0].from_server);

        // Server hits only belong to the query text that produced them.
        assert!(search(&store, account, "rockets").is_empty());

        // Non-text clauses are re-checked locally.
        store
            .record_server_search_hits(
                account,
                "rocket in:inbox",
                &[server_hit(Some("Project X"), "launch")],
            )
            .expect("hits should record");
        assert!(search(&store, account, "rocket in:inbox").is_empty());
        // ...and recording replaced the earlier query's hits.
        assert!(search(&store, account, "rocket").is_empty());

        // A thread the local index also finds is listed once, as local.
        store
            .record_server_search_hits(account, "budget", &[server_hit(None, "budget")])
            .expect("hits should record");
        let hits = store
            .search_threads(account, "budget", 10)
            .expect("search should run");
        assert_eq!(hits.len(), 2);
        assert!(hits.iter().all(|hit| !hit.from_server));
    }
}
