//! The VacationResponse data type (RFC 8621 section 8): the singleton's
//! `/get` and `/set` as they are written, and the answers as they are
//! read, from the hand-written shapes in `tests/fixtures/shapes`.

use std::{fs, path::Path};

use jmap_wire::{
    Get, GetResponse, PatchObject, Request, Response, Session, Set, SetErrorType, SetOutcome,
    SetResponse, capability,
    mail::{UtcDate, VacationResponse, VacationResponseRecord, VacationResponseUpdate},
};
use serde_json::{Value, json};

fn fixture(server: &str, name: &str) -> Response {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(server)
        .join(name);
    let text = fs::read_to_string(&path).unwrap_or_else(|error| panic!("{path:?}: {error}"));
    serde_json::from_str(&text).unwrap_or_else(|error| panic!("{path:?}: {error}"))
}

#[test]
fn the_singleton_is_read_with_the_vacation_capability_alone() {
    let mut request = Request::new();
    request
        .call(Get::<VacationResponse>::new("a1").ids([VacationResponse::SINGLETON]))
        .expect("encodes");
    assert_eq!(
        serde_json::to_value(&request).expect("encodes"),
        json!({
            "using": [capability::CORE, capability::VACATION_RESPONSE],
            "methodCalls": [
                ["VacationResponse/get", {"accountId": "a1", "ids": ["singleton"]}, "c0"]
            ]
        })
    );
}

#[test]
fn an_update_sets_each_property_and_clears_with_null() {
    let mut set = Set::<VacationResponse>::new("a1");
    set.update(
        VacationResponse::SINGLETON,
        VacationResponseUpdate::new()
            .enabled(true)
            .from_date(Some(UtcDate::new("2026-12-20T00:00:00Z")))
            .to_date(None)
            .subject(Some("Away".to_owned()))
            .text_body(Some("Back on the 5th.".to_owned()))
            .html_body(None),
    );
    let mut request = Request::new();
    request.call(set).expect("encodes");
    assert_eq!(
        serde_json::to_value(&request).expect("encodes"),
        json!({
            "using": [capability::CORE, capability::VACATION_RESPONSE],
            "methodCalls": [["VacationResponse/set", {
                "accountId": "a1",
                "update": {"singleton": {
                    "isEnabled": true,
                    "fromDate": "2026-12-20T00:00:00Z",
                    "toDate": null,
                    "subject": "Away",
                    "textBody": "Back on the 5th.",
                    "htmlBody": null
                }}
            }, "c0"]]
        })
    );

    // A property left alone is not in the patch.
    let patch = PatchObject::from(VacationResponseUpdate::new().enabled(false));
    assert_eq!(
        patch.entries().collect::<Vec<_>>(),
        [("isEnabled", &Value::Bool(false))]
    );
    assert!(PatchObject::from(VacationResponseUpdate::new()).is_empty());
}

#[test]
fn the_singleton_is_read_leniently() {
    let response = fixture("shapes", "vacationresponse-get.json");
    let [first, odd] = response.method_responses.as_slice() else {
        panic!("two answers");
    };
    let answer: GetResponse<VacationResponseRecord> =
        serde_json::from_value(first.arguments.clone()).expect("decodes");
    let [reply] = answer.list.as_slice() else {
        panic!("one record");
    };
    assert_eq!(reply.id.as_deref(), Some(VacationResponse::SINGLETON));
    assert_eq!(reply.is_enabled, Some(true));
    assert_eq!(
        reply.from_date.as_ref().map(UtcDate::as_str),
        Some("2026-12-20T00:00:00Z")
    );
    assert_eq!(reply.to_date, None);
    assert_eq!(reply.subject, None);
    assert_eq!(reply.text_body.as_deref(), Some("Away until January."));
    assert_eq!(
        reply.html_body.as_deref(),
        Some("<p>Away until <b>January</b>.</p>")
    );
    assert_eq!(reply.extra["replyOnce"], true, "kept, not lost");

    // Values of another type cost only their property.
    let answer: GetResponse<VacationResponseRecord> =
        serde_json::from_value(odd.arguments.clone()).expect("decodes");
    let reply = &answer.list[0];
    assert_eq!(reply.is_enabled, None);
    assert_eq!(reply.from_date, None);
    assert_eq!(reply.extra["isEnabled"], "yes");
    assert_eq!(reply.extra["fromDate"], 20_261_220);
}

#[test]
fn set_answers_say_what_became_of_the_singleton() {
    let response = fixture("shapes", "vacationresponse-set.json");
    let [done, refused] = response.method_responses.as_slice() else {
        panic!("two answers");
    };
    let done: SetResponse<VacationResponseRecord> =
        serde_json::from_value(done.arguments.clone()).expect("decodes");
    assert!(
        done.outcome_of_update(VacationResponse::SINGLETON)
            .is_done()
    );
    // Creating or destroying the singleton is refused (section 8.2).
    assert_eq!(
        done.outcome_of_create("k0")
            .refusal()
            .map(|error| error.error_type.clone()),
        Some(SetErrorType::Singleton)
    );
    assert_eq!(
        done.outcome_of_destroy(VacationResponse::SINGLETON)
            .refusal()
            .map(|error| error.error_type.clone()),
        Some(SetErrorType::Singleton)
    );

    let refused: SetResponse<VacationResponseRecord> =
        serde_json::from_value(refused.arguments.clone()).expect("decodes");
    let SetOutcome::Refused(error) = refused.outcome_of_update(VacationResponse::SINGLETON) else {
        panic!("refused");
    };
    assert_eq!(error.error_type, SetErrorType::InvalidProperties);
    assert_eq!(
        error.description.as_deref(),
        Some("toDate is before fromDate")
    );
}

#[test]
fn james_offers_the_vacation_capability() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/james-3.9/session.json");
    let session: Session =
        serde_json::from_str(&fs::read_to_string(path).expect("the session")).expect("decodes");
    assert!(session.has_capability(capability::VACATION_RESPONSE));
    let account = session
        .primary_account(capability::MAIL)
        .expect("a mail account");
    assert!(
        session.accounts[account]
            .account_capabilities
            .contains_key(capability::VACATION_RESPONSE)
    );
}
