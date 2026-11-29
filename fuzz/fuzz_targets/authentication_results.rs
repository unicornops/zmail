#![no_main]
//! Fuzzes the `Authentication-Results` reader (RFC 8601,
//! `zmail_security::authentication_results`): a value a receiving server
//! writes with text from the sender in it (addresses, comments), parsed
//! for the sender-safety banner and "Always load remote content".
//!
//! Byte 0 picks the From domain and whether an authserv-id is expected;
//! the rest is the field's value. Besides the sanitizer, it checks that:
//! * the parser keeps within its limits and lowercases every keyword;
//! * the trust rule agrees with the parser, and a known authserv-id that
//!   the field does not name (or a field naming none, as Microsoft's)
//!   gives no result;
//! * a fail is never reported as confirmed, and nothing is confirmed
//!   without a From domain;
//! * only the topmost of several values is ever kept.

use libfuzzer_sys::fuzz_target;
use std::hint::black_box;
use zmail_core::threading::{MAX_AUTHENTICATION_RESULTS_LEN, topmost_authentication_results};
use zmail_security::authentication_results::{
    FromDomainCheck, MAX_PROPERTIES, MAX_RESULTS, parse, sender_checks, sender_confirmed, trusted,
};

const DOMAINS: [&str; 4] = [
    "example.com",
    "news.example.com",
    "xn--mller-kva.example",
    "",
];

fuzz_target!(|data: &[u8]| {
    let Some((&control, rest)) = data.split_first() else {
        return;
    };
    let value = String::from_utf8_lossy(rest);
    let from = DOMAINS[usize::from(control & 3)];
    let from = (!from.is_empty()).then_some(from);

    match parse(&value) {
        Ok(results) => {
            assert!(value.len() <= MAX_AUTHENTICATION_RESULTS_LEN);
            if let Some(authserv_id) = &results.authserv_id {
                assert!(!authserv_id.trim().is_empty());
            }
            assert!(results.results.len() <= MAX_RESULTS);
            for result in &results.results {
                assert!(result.properties.len() <= MAX_PROPERTIES);
                for keyword in [&result.method, &result.result] {
                    assert!(!keyword.is_empty());
                    assert!(!keyword.bytes().any(|byte| byte.is_ascii_uppercase()));
                }
            }
            let checks = sender_checks(&results, from);
            if checks.dmarc.iter().any(|result| result == "fail") {
                assert_eq!(checks.from_domain, FromDomainCheck::Failed);
            }
            if from.is_none() {
                assert_ne!(checks.from_domain, FromDomainCheck::Confirmed);
            }
            black_box(checks.summary());

            assert_eq!(trusted(Some(&value), None).as_ref(), Some(&results));
            if control & 4 != 0 {
                // A known authserv-id the field does not name, or a field
                // that names none: no result.
                let other = format!("{}.other", results.authserv_id.as_deref().unwrap_or("mx"));
                assert_eq!(trusted(Some(&value), Some(&other)), None);
            }
            if let Some(from) = from {
                black_box(sender_confirmed(&format!("Kai <kai@{from}>"), Some(&value)));
            }
        }
        Err(_) => {
            assert_eq!(trusted(Some(&value), None), None);
            assert!(!sender_confirmed("Kai <kai@example.com>", Some(&value)));
        }
    }

    // Split on a line break: the first part is the topmost field.
    let fields: Vec<&str> = value.split('\n').collect();
    let kept = topmost_authentication_results(fields.iter().copied());
    if let Some(kept) = kept {
        assert_eq!(kept, fields[0].trim());
    }
});
