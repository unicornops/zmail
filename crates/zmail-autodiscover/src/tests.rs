//! Discovery ordering against fake network services.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use url::Url;

use crate::{
    Discovery, DnsLookup, EmailAddress, Fetch, FetchResponse, IspdbConsent, MailSettings, MxRecord,
    Network, PortProbe, Provider, Security, Source, SrvRecord, Step, StepOutcome, discover,
    run_step,
};

const AUTOCONFIG_URL: &str = "https://autoconfig.example.com/mail/config-v1.1.xml";
const WELL_KNOWN_AUTOCONFIG_URL: &str =
    "https://example.com/.well-known/autoconfig/mail/config-v1.1.xml";
const ISPDB_URL: &str = "https://autoconfig.thunderbird.net/v1.1/example.com";
const WELL_KNOWN_JMAP_URL: &str = "https://example.com/.well-known/jmap";

/// Serves canned responses and records every URL asked for. Unknown URLs
/// are 404s.
#[derive(Default)]
struct FakeWeb {
    responses: HashMap<String, Result<FetchResponse, String>>,
    requested: Mutex<Vec<String>>,
}

impl FakeWeb {
    fn serve(mut self, url: &str, status: u16, final_url: &str, body: &[u8]) -> Self {
        let response = FetchResponse {
            status,
            url: Url::parse(final_url).expect("valid URL"),
            body: body.to_vec(),
        };
        self.responses.insert(url.to_owned(), Ok(response));
        self
    }

    fn fail(mut self, url: &str, error: &str) -> Self {
        self.responses.insert(url.to_owned(), Err(error.to_owned()));
        self
    }

    fn requested(&self) -> Vec<String> {
        self.requested.lock().expect("lock").clone()
    }
}

impl Fetch for FakeWeb {
    fn get(&self, url: &Url) -> Result<FetchResponse, String> {
        self.requested.lock().expect("lock").push(url.to_string());
        self.responses
            .get(url.as_str())
            .cloned()
            .unwrap_or_else(|| {
                Ok(FetchResponse {
                    status: 404,
                    url: url.clone(),
                    body: Vec::new(),
                })
            })
    }
}

#[derive(Default)]
struct FakeDns {
    srv: HashMap<String, Vec<SrvRecord>>,
    mx: Vec<MxRecord>,
}

impl DnsLookup for FakeDns {
    fn srv(&self, name: &str) -> Result<Vec<SrvRecord>, String> {
        Ok(self.srv.get(name).cloned().unwrap_or_default())
    }

    fn mx(&self, _: &str) -> Result<Vec<MxRecord>, String> {
        Ok(self.mx.clone())
    }
}

/// Every port is closed unless listed.
#[derive(Default)]
struct FakePorts(Vec<(&'static str, u16)>);

impl PortProbe for FakePorts {
    fn reachable(&self, host: &str, port: u16) -> bool {
        self.0.contains(&(host, port))
    }
}

fn network(web: &Arc<FakeWeb>, dns: Option<FakeDns>, ports: FakePorts) -> Network {
    Network {
        fetch: web.clone(),
        dns: dns.map(|dns| Arc::new(dns) as Arc<dyn DnsLookup>),
        probe: Arc::new(ports),
    }
}

fn email() -> EmailAddress {
    EmailAddress::parse("jane@example.com").expect("valid address")
}

fn srv(target: &str, port: u16) -> Vec<SrvRecord> {
    vec![SrvRecord {
        priority: 0,
        weight: 1,
        port,
        target: target.to_owned(),
    }]
}

fn steps_run(discovery: &Discovery) -> Vec<Step> {
    discovery
        .reports()
        .iter()
        .map(|report| report.step)
        .collect()
}

#[test]
fn without_dns_the_dns_steps_are_left_out() {
    let discovery = Discovery::new(email(), false);
    assert_eq!(
        discovery.steps(),
        [
            Step::DomainAutoconfig,
            Step::WellKnownJmap,
            Step::Ispdb,
            Step::HostnameGuess
        ]
    );
    assert_eq!(Discovery::new(email(), true).steps(), Step::ORDER);
}

#[test]
fn the_domains_own_autoconfig_ends_discovery_before_ispdb() {
    let web = Arc::new(FakeWeb::default().serve(
        AUTOCONFIG_URL,
        200,
        AUTOCONFIG_URL,
        include_bytes!("../fixtures/example-autoconfig.xml"),
    ));
    let discovery = discover(
        email(),
        true,
        &network(&web, None, FakePorts::default()),
        |_| {},
    );
    assert_eq!(steps_run(&discovery), [Step::DomainAutoconfig]);
    let Some(MailSettings::ImapSmtp { imap, smtp }) = discovery.result() else {
        panic!("expected IMAP and SMTP: {:?}", discovery.result());
    };
    let source = Source::DomainAutoconfig {
        url: AUTOCONFIG_URL.to_owned(),
    };
    assert_eq!(imap.source, source);
    assert_eq!(smtp.source, source);
    assert_eq!(web.requested(), [AUTOCONFIG_URL]);
}

#[test]
fn ispdb_waits_for_consent_and_is_skipped_when_declined() {
    let web = Arc::new(FakeWeb::default().serve(
        ISPDB_URL,
        200,
        ISPDB_URL,
        include_bytes!("../fixtures/example-autoconfig.xml"),
    ));
    let network = network(
        &web,
        None,
        FakePorts(vec![("imap.example.com", 993), ("smtp.example.com", 465)]),
    );
    let mut discovery = Discovery::new(email(), false);
    while let Some(step) = discovery.next_step() {
        let result = run_step(step, discovery.email(), &network);
        discovery.record(step, result);
    }
    // Both of the domain's own sources came up empty: stop and ask.
    assert!(discovery.needs_consent());
    assert!(!discovery.is_finished());
    assert_eq!(
        steps_run(&discovery),
        [Step::DomainAutoconfig, Step::WellKnownJmap]
    );
    assert!(
        !web.requested()
            .iter()
            .any(|url| url.contains("thunderbird.net")),
        "ISPDB must not be contacted before consent: {:?}",
        web.requested()
    );

    discovery.set_ispdb_consent(false);
    assert_eq!(discovery.ispdb_consent(), IspdbConsent::Declined);
    assert_eq!(discovery.next_step(), Some(Step::HostnameGuess));
    let result = run_step(Step::HostnameGuess, discovery.email(), &network);
    discovery.record(Step::HostnameGuess, result);
    assert!(discovery.is_finished());
    assert_eq!(
        discovery.reports()[2].outcome,
        StepOutcome::Skipped,
        "the declined ISPDB step shows as skipped"
    );
    let Some(MailSettings::ImapSmtp { imap, smtp }) = discovery.result() else {
        panic!("expected a hostname guess: {:?}", discovery.result());
    };
    assert_eq!(imap.source, Source::HostnameGuess);
    assert_eq!(smtp.value.security, Security::Tls);
    assert!(
        !web.requested()
            .iter()
            .any(|url| url.contains("thunderbird.net"))
    );
}

#[test]
fn ispdb_runs_with_consent() {
    let web = Arc::new(FakeWeb::default().serve(
        ISPDB_URL,
        200,
        ISPDB_URL,
        include_bytes!("../fixtures/example-autoconfig.xml"),
    ));
    let discovery = discover(
        email(),
        true,
        &network(&web, None, FakePorts::default()),
        |_| {},
    );
    assert_eq!(
        steps_run(&discovery),
        [Step::DomainAutoconfig, Step::WellKnownJmap, Step::Ispdb]
    );
    let Some(MailSettings::ImapSmtp { imap, .. }) = discovery.result() else {
        panic!("expected ISPDB settings: {:?}", discovery.result());
    };
    assert_eq!(
        imap.source,
        Source::Ispdb {
            url: ISPDB_URL.to_owned()
        }
    );
    // Only the domain's own URLs and ISPDB were asked, in that order, and
    // no URL carries the address.
    assert_eq!(
        web.requested(),
        [
            AUTOCONFIG_URL,
            WELL_KNOWN_AUTOCONFIG_URL,
            WELL_KNOWN_JMAP_URL,
            ISPDB_URL
        ]
    );
    assert!(!web.requested().iter().any(|url| url.contains("jane")));
}

#[test]
fn well_known_jmap_follows_redirects_to_the_session() {
    let web = Arc::new(FakeWeb::default().serve(
        WELL_KNOWN_JMAP_URL,
        401,
        "https://api.example.com/jmap/session",
        b"",
    ));
    let discovery = discover(
        email(),
        false,
        &network(&web, None, FakePorts::default()),
        |_| {},
    );
    let Some(MailSettings::Jmap(jmap)) = discovery.result() else {
        panic!("expected JMAP: {:?}", discovery.result());
    };
    assert_eq!(
        jmap.value.session_url,
        "https://api.example.com/jmap/session"
    );
    assert_eq!(jmap.value.username, "jane@example.com");
    assert_eq!(
        jmap.source,
        Source::WellKnownJmap {
            url: WELL_KNOWN_JMAP_URL.to_owned()
        }
    );
}

#[test]
fn srv_records_come_first_and_need_no_http() {
    let web = Arc::new(FakeWeb::default());
    let dns = FakeDns {
        srv: HashMap::from([
            (
                "_imaps._tcp.example.com".to_owned(),
                srv("imap.example.com.", 993),
            ),
            (
                "_submission._tcp.example.com".to_owned(),
                srv("smtp.example.com.", 587),
            ),
            ("_submissions._tcp.example.com".to_owned(), srv(".", 0)),
        ]),
        mx: Vec::new(),
    };
    let discovery = discover(
        email(),
        false,
        &network(&web, Some(dns), FakePorts::default()),
        |_| {},
    );
    assert_eq!(steps_run(&discovery), [Step::DnsSrv]);
    let Some(MailSettings::ImapSmtp { imap, smtp }) = discovery.result() else {
        panic!("expected SRV settings: {:?}", discovery.result());
    };
    assert_eq!(
        (imap.value.host.as_str(), imap.value.port),
        ("imap.example.com", 993)
    );
    // `_submissions` says "not offered", so STARTTLS submission is used.
    assert_eq!(smtp.value.security, Security::StartTls);
    assert_eq!(
        smtp.source,
        Source::DnsSrv {
            record: "_submission._tcp.example.com".to_owned(),
            outside_domain: false,
        }
    );
    assert!(web.requested().is_empty());
}

#[test]
fn partial_results_merge_with_each_servers_source() {
    // SRV finds IMAP only (inside the domain); the autoconfig file
    // supplies SMTP. The SRV IMAP server wins because it came first.
    let web = Arc::new(FakeWeb::default().serve(
        AUTOCONFIG_URL,
        200,
        AUTOCONFIG_URL,
        include_bytes!("../fixtures/example-autoconfig.xml"),
    ));
    let dns = FakeDns {
        srv: HashMap::from([(
            "_imaps._tcp.example.com".to_owned(),
            srv("mail.example.com", 993),
        )]),
        mx: Vec::new(),
    };
    let discovery = discover(
        email(),
        false,
        &network(&web, Some(dns), FakePorts::default()),
        |_| {},
    );
    let Some(MailSettings::ImapSmtp { imap, smtp }) = discovery.result() else {
        panic!("expected merged settings: {:?}", discovery.result());
    };
    assert_eq!(imap.value.host, "mail.example.com");
    assert!(matches!(imap.source, Source::DnsSrv { .. }));
    assert_eq!(smtp.value.host, "smtp.example.com");
    assert!(matches!(smtp.source, Source::DomainAutoconfig { .. }));
}

/// SRV records pointing at a hosting provider outside example.com.
fn hosted_srv() -> FakeDns {
    FakeDns {
        srv: HashMap::from([
            (
                "_imaps._tcp.example.com".to_owned(),
                srv("mail.hosting.example.net.", 993),
            ),
            (
                "_submissions._tcp.example.com".to_owned(),
                srv("mail.hosting.example.net.", 465),
            ),
        ]),
        mx: Vec::new(),
    }
}

#[test]
fn srv_outside_the_domain_ranks_below_the_domains_own_https_sources() {
    let web = Arc::new(FakeWeb::default().serve(
        AUTOCONFIG_URL,
        200,
        AUTOCONFIG_URL,
        include_bytes!("../fixtures/example-autoconfig.xml"),
    ));
    let discovery = discover(
        email(),
        false,
        &network(&web, Some(hosted_srv()), FakePorts::default()),
        |_| {},
    );
    assert_eq!(
        steps_run(&discovery),
        [Step::DnsSrv, Step::DomainAutoconfig],
        "an SRV answer outside the domain does not end discovery"
    );
    let Some(MailSettings::ImapSmtp { imap, smtp }) = discovery.result() else {
        panic!("expected the autoconfig settings: {:?}", discovery.result());
    };
    assert_eq!(imap.value.host, "imap.example.com");
    assert!(matches!(imap.source, Source::DomainAutoconfig { .. }));
    assert!(matches!(smtp.source, Source::DomainAutoconfig { .. }));
    let StepOutcome::Found { note: Some(note) } = &discovery.reports()[0].outcome else {
        panic!(
            "the SRV step says what it held back: {:?}",
            discovery.reports()
        );
    };
    assert!(note.contains("mail.hosting.example.net"), "{note}");
}

#[test]
fn srv_outside_the_domain_is_offered_for_confirmation_when_nothing_better_answers() {
    let web = Arc::new(FakeWeb::default());
    let discovery = discover(
        email(),
        false,
        &network(&web, Some(hosted_srv()), FakePorts::default()),
        |_| {},
    );
    assert_eq!(
        steps_run(&discovery),
        [Step::DnsSrv, Step::DomainAutoconfig, Step::WellKnownJmap],
        "the domain's HTTPS sources run first, and nothing after them"
    );
    assert!(!discovery.needs_consent());
    let settings = discovery.result().expect("the SRV servers are offered");
    let MailSettings::ImapSmtp { imap, smtp } = &settings else {
        panic!("expected IMAP and SMTP: {settings:?}");
    };
    assert_eq!(imap.value.host, "mail.hosting.example.net");
    assert_eq!(
        imap.source,
        Source::DnsSrv {
            record: "_imaps._tcp.example.com".to_owned(),
            outside_domain: true,
        }
    );
    assert!(imap.source.needs_confirmation() && smtp.source.needs_confirmation());
    assert_eq!(settings.unconfirmed_hosts(), ["mail.hosting.example.net"]);
    // Before the HTTPS steps have run it is not a result, and the manual
    // form is never filled with it silently.
    let mut early = Discovery::new(email(), true);
    early.record(
        Step::DnsSrv,
        run_step(
            Step::DnsSrv,
            &email(),
            &network(&web, Some(hosted_srv()), FakePorts::default()),
        ),
    );
    assert!(early.result().is_none());
    assert_eq!(early.partial(), (None, None));
}

#[test]
fn srv_inside_the_domain_or_at_a_known_provider_is_used_at_once() {
    for (target, port) in [
        ("example.com.", 993),
        ("imap.mail.example.com.", 993),
        ("imap.gmail.com.", 993),
    ] {
        let dns = FakeDns {
            srv: HashMap::from([
                ("_imaps._tcp.example.com".to_owned(), srv(target, port)),
                (
                    "_submissions._tcp.example.com".to_owned(),
                    srv("smtp.example.com.", 465),
                ),
            ]),
            mx: Vec::new(),
        };
        let web = Arc::new(FakeWeb::default());
        let discovery = discover(
            email(),
            false,
            &network(&web, Some(dns), FakePorts::default()),
            |_| {},
        );
        assert_eq!(steps_run(&discovery), [Step::DnsSrv], "{target}");
        let settings = discovery.result().expect("SRV settings");
        assert!(settings.unconfirmed_hosts().is_empty(), "{target}");
    }
    // Fastmail's JMAP server, as its customers' domains publish it.
    let dns = FakeDns {
        srv: HashMap::from([(
            "_jmap._tcp.example.com".to_owned(),
            srv("api.fastmail.com.", 443),
        )]),
        mx: Vec::new(),
    };
    let discovery = discover(
        email(),
        false,
        &network(
            &Arc::new(FakeWeb::default()),
            Some(dns),
            FakePorts::default(),
        ),
        |_| {},
    );
    assert_eq!(steps_run(&discovery), [Step::DnsSrv]);
    assert!(matches!(discovery.result(), Some(MailSettings::Jmap(_))));
}

#[test]
fn the_domain_check_matches_whole_labels() {
    use crate::dns::trusted_target;
    for inside in ["example.com", "Mail.Example.com.", "a.b.example.com"] {
        assert!(trusted_target("example.com", inside), "{inside}");
    }
    for outside in [
        "notexample.com",
        "example.com.evil.net",
        "example.net",
        "mail.example.co",
    ] {
        assert!(!trusted_target("example.com", outside), "{outside}");
    }
    assert!(trusted_target("example.com", "outlook.office365.com"));
    assert!(trusted_target("example.com", "smtp.mail.me.com"));
}

#[test]
fn mx_guess_spots_hosted_domains_after_ispdb() {
    let web = Arc::new(FakeWeb::default());
    let dns = FakeDns {
        srv: HashMap::new(),
        mx: vec![
            MxRecord {
                preference: 10,
                exchange: "alt1.aspmx.l.google.com.".to_owned(),
            },
            MxRecord {
                preference: 1,
                exchange: "aspmx.l.google.com.".to_owned(),
            },
        ],
    };
    let mut started = Vec::new();
    let discovery = discover(
        email(),
        false,
        &network(&web, Some(dns), FakePorts::default()),
        |step| started.push(step),
    );
    assert_eq!(
        started,
        [
            Step::DnsSrv,
            Step::DomainAutoconfig,
            Step::WellKnownJmap,
            Step::MxGuess
        ],
        "ISPDB was declined, so MX follows the domain's own sources"
    );
    let Some(MailSettings::ImapSmtp { imap, .. }) = discovery.result() else {
        panic!("expected Google settings: {:?}", discovery.result());
    };
    assert_eq!(imap.value.host, "imap.gmail.com");
    assert_eq!(
        imap.source,
        Source::MxGuess {
            mx_host: "aspmx.l.google.com".to_owned(),
            provider: Provider::Google,
        }
    );
}

#[test]
fn a_failing_step_is_reported_and_discovery_moves_on() {
    let web = Arc::new(
        FakeWeb::default()
            .fail(AUTOCONFIG_URL, "connection timed out")
            .fail(WELL_KNOWN_AUTOCONFIG_URL, "certificate not valid for name"),
    );
    let discovery = discover(
        email(),
        false,
        &network(&web, None, FakePorts::default()),
        |_| {},
    );
    assert!(discovery.result().is_none());
    assert!(discovery.is_finished());
    let StepOutcome::Failed(error) = &discovery.reports()[0].outcome else {
        panic!("expected a failure: {:?}", discovery.reports());
    };
    assert!(
        error.contains("timed out") && error.contains("certificate"),
        "{error}"
    );
    assert_eq!(
        steps_run(&discovery),
        [
            Step::DomainAutoconfig,
            Step::WellKnownJmap,
            Step::Ispdb,
            Step::HostnameGuess
        ]
    );
}

#[test]
fn a_starttls_only_imap_server_is_used() {
    let web = Arc::new(FakeWeb::default().serve(
        AUTOCONFIG_URL,
        200,
        AUTOCONFIG_URL,
        include_bytes!("../fixtures/starttls-only.xml"),
    ));
    let discovery = discover(
        email(),
        false,
        &network(&web, None, FakePorts::default()),
        |_| {},
    );
    let Some(MailSettings::ImapSmtp { imap, smtp }) = discovery.result() else {
        panic!("expected the autoconfig settings: {:?}", discovery.result());
    };
    assert_eq!(
        (imap.value.port, imap.value.security),
        (143, Security::StartTls)
    );
    assert_eq!(
        (smtp.value.port, smtp.value.security),
        (587, Security::StartTls)
    );
    assert_eq!(
        discovery.reports()[0].outcome,
        StepOutcome::Found { note: None },
        "nothing is skipped"
    );
}

/// `_imaps._tcp` (implicit TLS) ranks above `_imap._tcp` (STARTTLS), as
/// `_submissions` does above `_submission` (RFC 8314 section 5.1), and
/// `_imap._tcp` is used when `_imaps._tcp` is missing or says "not
/// offered".
#[test]
fn srv_imap_falls_back_from_imaps_to_starttls() {
    let lookup = |imaps: Option<Vec<SrvRecord>>| {
        let mut srv = HashMap::from([
            (
                "_imap._tcp.example.com".to_owned(),
                srv("imap.example.com.", 143),
            ),
            (
                "_submissions._tcp.example.com".to_owned(),
                srv("smtp.example.com.", 465),
            ),
        ]);
        if let Some(imaps) = imaps {
            srv.insert("_imaps._tcp.example.com".to_owned(), imaps);
        }
        let web = Arc::new(FakeWeb::default());
        let discovery = discover(
            email(),
            false,
            &network(
                &web,
                Some(FakeDns {
                    srv,
                    mx: Vec::new(),
                }),
                FakePorts::default(),
            ),
            |_| {},
        );
        assert_eq!(steps_run(&discovery), [Step::DnsSrv]);
        let Some(MailSettings::ImapSmtp { imap, .. }) = discovery.result() else {
            panic!("expected SRV settings: {:?}", discovery.result());
        };
        imap
    };

    let imap = lookup(Some(srv("imap.example.com.", 993)));
    assert_eq!((imap.value.port, imap.value.security), (993, Security::Tls));

    for imaps in [None, Some(srv(".", 0))] {
        let imap = lookup(imaps);
        assert_eq!(
            (imap.value.port, imap.value.security),
            (143, Security::StartTls)
        );
        assert_eq!(
            imap.source,
            Source::DnsSrv {
                record: "_imap._tcp.example.com".to_owned(),
                outside_domain: false,
            }
        );
    }
}

/// A STARTTLS SRV record outside the mail domain is held back and needs
/// confirming, exactly as an `_imaps._tcp` one does (#466).
#[test]
fn srv_starttls_outside_the_domain_still_needs_confirmation() {
    let dns = FakeDns {
        srv: HashMap::from([
            (
                "_imap._tcp.example.com".to_owned(),
                srv("mail.hosting.example.net.", 143),
            ),
            (
                "_submissions._tcp.example.com".to_owned(),
                srv("mail.hosting.example.net.", 465),
            ),
        ]),
        mx: Vec::new(),
    };
    let web = Arc::new(FakeWeb::default());
    let discovery = discover(
        email(),
        false,
        &network(&web, Some(dns), FakePorts::default()),
        |_| {},
    );
    assert_eq!(
        steps_run(&discovery),
        [Step::DnsSrv, Step::DomainAutoconfig, Step::WellKnownJmap]
    );
    let settings = discovery.result().expect("the SRV servers are offered");
    let MailSettings::ImapSmtp { imap, .. } = &settings else {
        panic!("expected IMAP and SMTP: {settings:?}");
    };
    assert_eq!(imap.value.security, Security::StartTls);
    assert!(imap.source.needs_confirmation());
    assert_eq!(settings.unconfirmed_hosts(), ["mail.hosting.example.net"]);
}

/// A resolver whose every lookup fails, as with no network or a broken
/// resolver configuration.
struct BrokenDns;

impl DnsLookup for BrokenDns {
    fn srv(&self, _: &str) -> Result<Vec<SrvRecord>, String> {
        Err("timed out".to_owned())
    }

    fn mx(&self, _: &str) -> Result<Vec<MxRecord>, String> {
        Err("timed out".to_owned())
    }
}

#[test]
fn dns_failures_are_reported_but_never_stop_discovery() {
    let web = Arc::new(FakeWeb::default().serve(
        AUTOCONFIG_URL,
        200,
        AUTOCONFIG_URL,
        include_bytes!("../fixtures/example-autoconfig.xml"),
    ));
    let network = Network {
        fetch: web.clone(),
        dns: Some(Arc::new(BrokenDns)),
        probe: Arc::new(FakePorts::default()),
    };
    let discovery = discover(email(), false, &network, |_| {});
    assert_eq!(
        steps_run(&discovery),
        [Step::DnsSrv, Step::DomainAutoconfig]
    );
    let StepOutcome::NothingFound { note: Some(note) } = &discovery.reports()[0].outcome else {
        panic!(
            "a failed SRV lookup is nothing found: {:?}",
            discovery.reports()
        );
    };
    assert!(
        note.contains("DNS lookup failed") && note.contains("_imaps._tcp.example.com"),
        "{note}"
    );
    assert!(
        discovery.result().is_some(),
        "the autoconfig file still counts"
    );

    // The MX step after a declined ISPDB lookup, failing the same way.
    let network = Network {
        fetch: Arc::new(FakeWeb::default()),
        ..network
    };
    let discovery = discover(email(), false, &network, |_| {});
    let mx = discovery
        .reports()
        .iter()
        .find(|report| report.step == Step::MxGuess)
        .expect("the MX step ran");
    assert!(
        matches!(&mx.outcome, StepOutcome::NothingFound { note: Some(note) } if note.contains("timed out")),
        "{mx:?}"
    );
    assert_eq!(
        discovery.reports().last().map(|report| report.step),
        Some(Step::HostnameGuess),
        "discovery carries on to the last step"
    );
}

#[test]
fn srv_finds_jmap_first() {
    let dns = FakeDns {
        srv: HashMap::from([
            (
                "_jmap._tcp.example.com".to_owned(),
                srv("api.example.com.", 443),
            ),
            (
                "_imaps._tcp.example.com".to_owned(),
                srv("imap.example.com.", 993),
            ),
        ]),
        mx: Vec::new(),
    };
    let findings = run_step(
        Step::DnsSrv,
        &email(),
        &network(
            &Arc::new(FakeWeb::default()),
            Some(dns),
            FakePorts::default(),
        ),
    )
    .expect("the step never fails");
    let jmap = findings.jmap.expect("JMAP found");
    assert_eq!(
        jmap.value.session_url,
        "https://api.example.com/.well-known/jmap"
    );
    assert!(findings.imap.is_none(), "JMAP wins outright");
}

/// Real lookups through the system resolver. Needs network access, so it
/// only runs on request:
/// `cargo test -p zmail-autodiscover -- --ignored --nocapture`.
#[test]
#[ignore = "needs network access"]
fn system_dns_answers_real_queries() {
    let dns = crate::SystemDns::new();
    for name in [
        "_imaps._tcp.fastmail.com",
        "_submission._tcp.fastmail.com",
        "_jmap._tcp.fastmail.com",
    ] {
        let records = dns.srv(name).expect("the SRV lookup works");
        println!("{name}: {records:?}");
        assert!(!records.is_empty(), "{name} has records");
    }
    for domain in ["gmail.com", "fastmail.com", "posteo.de"] {
        let records = dns.mx(domain).expect("the MX lookup works");
        println!("MX {domain}: {records:?}");
        assert!(!records.is_empty(), "{domain} has MX records");
    }
    // A name with no SRV records is an empty answer, not an error.
    let none = dns
        .srv("_imaps._tcp.example.com")
        .expect("NXDOMAIN is not an error");
    println!("_imaps._tcp.example.com: {none:?}");
    assert!(none.is_empty());
}
