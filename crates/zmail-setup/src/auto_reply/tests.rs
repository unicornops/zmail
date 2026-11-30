use zmail_core::{
    ProtocolKind,
    auto_reply::{AutoReply, AutoReplyChange, AutoReplyLimits, NO_DAYS_REFUSAL},
    time::{Date, TimeZone, clock_at},
};

use super::{
    AutoReplyField, AutoReplyForm, Availability, availability, change, messages, notice, status,
    validate, validate_with,
};

/// One hour ahead of UTC, as Dublin and London are not in winter; a fixed
/// zone so the tests don't depend on the machine's.
fn zone() -> TimeZone {
    clock_at("2026-11-29T10:00:00+01:00")
        .expect("a clock")
        .time_zone()
        .clone()
}

fn day(text: &str) -> Date {
    Date::parse(text).expect("a test day")
}

/// Away from 20 December to 4 January, both included, in [`zone`].
fn away() -> AutoReply {
    AutoReply {
        enabled: true,
        from_date: Some("2026-12-19T23:00:00Z".to_owned()),
        to_date: Some("2027-01-04T23:00:00Z".to_owned()),
        subject: Some("Away".to_owned()),
        text_body: Some("Back on 5 January.".to_owned()),
        html_body: None,
    }
}

fn form() -> AutoReplyForm {
    AutoReplyForm::from_reply(&away(), &zone())
}

#[test]
fn the_form_shows_the_days_in_the_users_zone() {
    let form = form();
    assert!(form.enabled);
    assert_eq!(form.value(AutoReplyField::FirstDay), "2026-12-20");
    assert_eq!(
        form.value(AutoReplyField::LastDay),
        "2027-01-04",
        "the end is the moment after the last day"
    );
    assert_eq!(form.value(AutoReplyField::Subject), "Away");
    assert_eq!(form.value(AutoReplyField::Message), "Back on 5 January.");

    // An end set elsewhere in the middle of a day: that day is the last.
    let afternoon = AutoReply {
        to_date: Some("2027-01-04T16:00:00Z".to_owned()),
        ..away()
    };
    assert_eq!(
        AutoReplyForm::from_reply(&afternoon, &zone()).value(AutoReplyField::LastDay),
        "2027-01-04"
    );
    let none = AutoReplyForm::from_reply(&AutoReply::default(), &zone());
    assert_eq!(none, AutoReplyForm::default());
    for field in AutoReplyField::ALL {
        assert!(!field.label().is_empty() && !field.placeholder().is_empty());
    }
}

#[test]
fn problems_are_found_field_by_field() {
    let today = day("2026-11-29");
    assert!(validate(&form(), today).is_empty());

    let mut bad = form();
    bad.set_value(AutoReplyField::FirstDay, "20/12/2026".to_owned());
    bad.set_value(AutoReplyField::Message, "  ".to_owned());
    let errors = validate(&bad, today);
    assert_eq!(
        errors.iter().map(|(field, _)| *field).collect::<Vec<_>>(),
        [AutoReplyField::FirstDay, AutoReplyField::Message]
    );
    assert_eq!(
        errors[0].1,
        "Enter a date like 2026-12-24, or leave it empty."
    );
    assert_eq!(errors[1].1, "Write the message people get back.");

    let mut backwards = form();
    backwards.set_value(AutoReplyField::LastDay, "2026-12-01".to_owned());
    assert_eq!(
        validate(&backwards, today),
        [(
            AutoReplyField::LastDay,
            "The last day can't be before the first day.".to_owned()
        )]
    );

    let mut past = form();
    past.set_value(AutoReplyField::FirstDay, String::new());
    past.set_value(AutoReplyField::LastDay, "2026-11-28".to_owned());
    assert_eq!(
        validate(&past, today),
        [(
            AutoReplyField::LastDay,
            "That day has passed, so no replies would go out.".to_owned()
        )]
    );

    // Switched off, nothing is needed.
    let off = AutoReplyForm {
        enabled: false,
        message: String::new(),
        ..past
    };
    assert!(validate(&off, today).is_empty());
}

#[test]
fn a_change_holds_only_what_the_user_changed() {
    assert!(change(&away(), &form(), &zone()).is_empty());

    let mut edited = form();
    edited.enabled = false;
    assert_eq!(
        change(&away(), &edited, &zone()),
        AutoReplyChange {
            enabled: Some(false),
            ..AutoReplyChange::default()
        }
    );

    // New days are whole days in the user's zone: the first from its
    // midnight, the last until the next midnight.
    let mut edited = form();
    edited.set_value(AutoReplyField::FirstDay, "2026-12-22".to_owned());
    edited.set_value(AutoReplyField::LastDay, String::new());
    edited.set_value(AutoReplyField::Subject, "  ".to_owned());
    assert_eq!(
        change(&away(), &edited, &zone()),
        AutoReplyChange {
            from_date: Some(Some("2026-12-21T23:00:00Z".to_owned())),
            to_date: Some(None),
            subject: Some(None),
            ..AutoReplyChange::default()
        }
    );
    let mut edited = form();
    edited.set_value(AutoReplyField::LastDay, "2027-01-06".to_owned());
    assert_eq!(
        change(&away(), &edited, &zone()).to_date,
        Some(Some("2027-01-06T23:00:00Z".to_owned()))
    );

    // A day left as it was keeps the server's exact time.
    let afternoon = AutoReply {
        to_date: Some("2027-01-04T16:00:00Z".to_owned()),
        ..away()
    };
    let shown = AutoReplyForm::from_reply(&afternoon, &zone());
    assert!(change(&afternoon, &shown, &zone()).is_empty());

    // A new message replaces a formatted one set elsewhere, which would
    // otherwise still say the old thing.
    let formatted = AutoReply {
        html_body: Some("<p>Back on <b>5 January</b>.</p>".to_owned()),
        ..away()
    };
    let mut edited = AutoReplyForm::from_reply(&formatted, &zone());
    edited.set_value(AutoReplyField::Message, "Back on 6 January.".to_owned());
    assert_eq!(
        change(&formatted, &edited, &zone()),
        AutoReplyChange {
            text_body: Some(Some("Back on 6 January.".to_owned())),
            html_body: Some(None),
            ..AutoReplyChange::default()
        }
    );
    let mut edited = AutoReplyForm::from_reply(&formatted, &zone());
    edited.enabled = false;
    assert_eq!(
        change(&formatted, &edited, &zone()).html_body,
        None,
        "left alone when the message is"
    );
}

#[test]
fn what_each_account_says() {
    let now = clock_at("2026-11-29T10:00:00+01:00").expect("a clock");
    let jmap = |stored| availability(ProtocolKind::Jmap, stored, AutoReplyLimits::default());
    assert_eq!(
        status(&jmap(Some(away())), &now),
        "From 20 Dec to 4 Jan 2027"
    );
    let on_now = AutoReply {
        from_date: None,
        ..away()
    };
    assert_eq!(
        status(&jmap(Some(on_now.clone())), &now),
        "On until 4 Jan 2027"
    );
    let open = AutoReply {
        to_date: None,
        from_date: None,
        ..away()
    };
    assert_eq!(status(&jmap(Some(open.clone())), &now), "On");
    let later = AutoReply {
        to_date: None,
        ..away()
    };
    assert_eq!(status(&jmap(Some(later.clone())), &now), "From 20 Dec");
    let ended = AutoReply {
        from_date: None,
        to_date: Some("2026-11-20T23:00:00Z".to_owned()),
        ..away()
    };
    assert_eq!(status(&jmap(Some(ended.clone())), &now), "Ended on 20 Nov");
    assert_eq!(status(&jmap(Some(AutoReply::default())), &now), "Off");

    assert_eq!(jmap(None), Availability::NotOffered);
    assert_eq!(
        status(&jmap(None), &now),
        "Not available for this account: its server doesn't offer automatic replies."
    );
    assert_eq!(
        status(
            &availability(ProtocolKind::Proton, None, AutoReplyLimits::default()),
            &now
        ),
        "Not available for this account yet: Zmail can't set Proton Mail's automatic replies."
    );
    assert!(
        availability(ProtocolKind::Jmap, Some(away()), AutoReplyLimits::default()).can_change()
    );

    // The quiet notice beside the account.
    assert_eq!(
        notice(&on_now, &now).as_deref(),
        Some("Automatic replies on until 4 Jan 2027")
    );
    assert_eq!(notice(&open, &now).as_deref(), Some("Automatic replies on"));
    assert_eq!(
        notice(&later, &now).as_deref(),
        Some("Automatic replies from 20 Dec")
    );
    assert_eq!(notice(&ended, &now), None);
    assert_eq!(notice(&AutoReply::default(), &now), None);

    assert_eq!(
        messages::saved("Fastmail", &on_now, &now),
        "Saved automatic replies for Fastmail: on until 4 Jan 2027."
    );
    assert_eq!(
        messages::saved("Fastmail", &AutoReply::default(), &now),
        "Saved automatic replies for Fastmail: off."
    );
    assert_eq!(
        messages::refused("Fastmail", "forbidden"),
        "Fastmail's server didn't take the automatic replies: forbidden"
    );
}

#[test]
fn imap_accounts_have_them_through_their_sieve_server() {
    let now = clock_at("2026-11-29T10:00:00+01:00").expect("a clock");
    let imap = |stored, limits| availability(ProtocolKind::Imap, stored, limits);
    let none = AutoReplyLimits::default();

    // A sync found ManageSieve with the vacation extension.
    let available = imap(Some(away()), none);
    assert_eq!(available, Availability::Available(away()));
    assert!(available.can_change());
    assert!(available.days_allowed());
    assert_eq!(status(&available, &now), "From 20 Dec to 4 Jan 2027");

    // Without the date extension: the reply, but no days.
    let undated = imap(
        Some(AutoReply::default()),
        AutoReplyLimits {
            no_days: true,
            ..none
        },
    );
    assert_eq!(undated, Availability::Undated(AutoReply::default()));
    assert!(undated.can_change());
    assert!(!undated.days_allowed());
    assert_eq!(undated.reply(), Some(&AutoReply::default()));
    assert_eq!(status(&undated, &now), "Off");

    // The user's own filters are active: Zmail won't touch them.
    let own = imap(
        Some(AutoReply::default()),
        AutoReplyLimits {
            own_filters: true,
            no_days: true,
        },
    );
    assert_eq!(own, Availability::OwnFilters);
    assert!(!own.can_change());
    assert_eq!(own.reply(), None);
    assert_eq!(
        status(&own, &now),
        "Not available for this account: your server already runs its own mail filters, \
         and Zmail won't change them."
    );

    // No ManageSieve found (or not looked for yet).
    assert_eq!(imap(None, none), Availability::NotOffered);
    assert_eq!(
        status(&imap(None, none), &now),
        "Not available for this account: its server doesn't offer automatic replies."
    );
}

#[test]
fn a_server_without_days_refuses_them_in_the_form() {
    let today = day("2026-11-29");
    assert!(validate_with(&form(), today, true).is_empty());
    assert_eq!(
        validate(&form(), today),
        validate_with(&form(), today, true)
    );
    assert_eq!(
        validate_with(&form(), today, false),
        [
            (AutoReplyField::FirstDay, NO_DAYS_REFUSAL.to_owned()),
            (AutoReplyField::LastDay, NO_DAYS_REFUSAL.to_owned()),
        ]
    );
    let mut last_only = form();
    last_only.set_value(AutoReplyField::FirstDay, String::new());
    assert_eq!(
        validate_with(&last_only, today, false),
        [(AutoReplyField::LastDay, NO_DAYS_REFUSAL.to_owned())]
    );
    let mut undated = last_only;
    undated.set_value(AutoReplyField::LastDay, " ".to_owned());
    assert!(validate_with(&undated, today, false).is_empty());
    assert_eq!(
        NO_DAYS_REFUSAL,
        "This server can't keep automatic replies to set days. Leave the days empty, \
         and switch them off when you are back."
    );
}
