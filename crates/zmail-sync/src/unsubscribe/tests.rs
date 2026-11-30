use std::{
    io::Read,
    net::{Ipv4Addr, TcpListener},
    sync::Mutex,
    thread,
    time::Instant,
};

use zmail_security::tls::test_ca;
use zmail_security::unsubscribe::is_public_address;

use super::*;

/// Answers every name with `addresses` and records the names asked for.
struct FixedResolver {
    addresses: io::Result<Vec<IpAddr>>,
    asked: Mutex<Vec<String>>,
}

impl FixedResolver {
    fn new(addresses: &[&str]) -> Arc<Self> {
        Arc::new(Self {
            addresses: Ok(addresses
                .iter()
                .map(|address| address.parse().expect("an address"))
                .collect()),
            asked: Mutex::new(Vec::new()),
        })
    }

    fn failing() -> Arc<Self> {
        Arc::new(Self {
            addresses: Err(io::Error::other("no such host")),
            asked: Mutex::new(Vec::new()),
        })
    }

    fn asked(&self) -> Vec<String> {
        self.asked.lock().expect("the lock").clone()
    }
}

impl HostResolver for FixedResolver {
    fn resolve(&self, host: String, port: u16) -> Resolving {
        self.asked.lock().expect("the lock").push(host);
        let addresses = match &self.addresses {
            Ok(addresses) => Ok(addresses
                .iter()
                .map(|address| SocketAddr::new(*address, port))
                .collect()),
            Err(error) => Err(io::Error::other(error.to_string())),
        };
        Box::pin(async move { addresses })
    }
}

/// Options that reach the loopback test server under the name
/// `localhost`, which its certificate names.
fn loopback() -> OneClickOptions {
    test_ca::trust();
    OneClickOptions::for_test(FixedResolver::new(&["127.0.0.1"]), |address| {
        address.is_loopback()
    })
}

fn url(text: &str) -> Url {
    Url::parse(text).expect("a URL")
}

/// What the server thread returned, or a failure when nothing reached it
/// within ten seconds (its thread is then left waiting).
fn served(server: thread::JoinHandle<io::Result<String>>) -> io::Result<String> {
    let (done, finished) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let _ = done.send(server.join().expect("the server thread"));
    });
    finished
        .recv_timeout(Duration::from_secs(10))
        .unwrap_or_else(|_| panic!("no request reached the server"))
}

async fn answered(response: &'static str) -> (OneClickOutcome, String) {
    let (port, server) = test_ca::serve_https_once(response);
    let outcome = send_one_click(
        &url(&format!("https://localhost:{port}/u/abc?list=7")),
        &loopback(),
    )
    .await;
    let request = served(server).expect("the server read a request");
    (outcome, request)
}

#[tokio::test]
async fn the_request_is_a_bare_one_click_post() {
    let (outcome, request) =
        answered("HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").await;
    assert_eq!(
        outcome,
        OneClickOutcome::Accepted {
            host: "localhost".to_owned()
        }
    );
    let (head, body) = request.split_once("\r\n\r\n").expect("a head and a body");
    assert_eq!(body, "List-Unsubscribe=One-Click");
    let mut lines = head.lines();
    assert_eq!(lines.next(), Some("POST /u/abc?list=7 HTTP/1.1"));
    let headers: Vec<(String, String)> = lines
        .map(|line| {
            let (name, value) = line.split_once(':').expect("a header line");
            (name.to_ascii_lowercase(), value.trim().to_owned())
        })
        .collect();
    let header = |name: &str| {
        headers
            .iter()
            .find(|(header, _)| header == name)
            .map(|(_, value)| value.as_str())
    };
    assert_eq!(
        header("content-type"),
        Some("application/x-www-form-urlencoded")
    );
    assert_eq!(header("content-length"), Some("26"));
    // Issue #649: Zmail's own name, the same for every user and version.
    assert_eq!(header("user-agent"), Some("Zmail"));
    assert!(header("host").is_some_and(|host| host.starts_with("localhost")));
    // Nothing about the user, and nothing to ask for a compressed answer.
    for name in [
        "cookie",
        "authorization",
        "referer",
        "origin",
        "accept-encoding",
        "proxy-authorization",
    ] {
        assert_eq!(header(name), None, "{name}");
    }
    let names: Vec<&str> = headers.iter().map(|(name, _)| name.as_str()).collect();
    for name in &names {
        assert!(
            [
                "host",
                "content-type",
                "content-length",
                "user-agent",
                "accept"
            ]
            .contains(name),
            "an unexpected header {name}: {names:?}"
        );
    }
}

#[tokio::test]
async fn a_redirect_is_reported_and_never_followed() {
    // The server answers once; following the redirect would need a
    // second request (and the address check would not cover it).
    let (outcome, request) = answered(
        "HTTP/1.1 302 Found\r\nLocation: http://192.168.1.1/admin\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(
        outcome,
        OneClickOutcome::Redirected {
            host: "localhost".to_owned(),
            status: 302
        }
    );
    assert!(request.starts_with("POST /u/abc?list=7 "));
}

#[tokio::test]
async fn an_error_status_is_a_refusal() {
    let (outcome, _) = answered(
        "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(
        outcome,
        OneClickOutcome::Refused {
            host: "localhost".to_owned(),
            status: 500
        }
    );
}

#[tokio::test]
async fn only_the_start_of_a_long_answer_is_read() {
    // The answer claims 64 MiB and sends 1 MiB: the request is done once
    // its status and the first 64 KiB are in.
    let mut response =
        b"HTTP/1.1 200 OK\r\nContent-Length: 67108864\r\nConnection: close\r\n\r\n".to_vec();
    response.extend(std::iter::repeat_n(b'x', 1024 * 1024));
    let (port, server) = test_ca::serve_https_once(response);
    let started = Instant::now();
    let outcome = send_one_click(&url(&format!("https://localhost:{port}/u")), &loopback()).await;
    assert_eq!(
        outcome,
        OneClickOutcome::Accepted {
            host: "localhost".to_owned()
        }
    );
    assert!(started.elapsed() < Duration::from_secs(10));
    // The server may see the connection dropped while it writes.
    let _ = served(server);
}

#[tokio::test]
async fn a_silent_list_times_out() {
    test_ca::trust();
    let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
    let port = listener.local_addr().expect("an address").port();
    let server = thread::spawn(move || {
        let mut stream = test_ca::accept(&listener)?;
        let mut buffer = [0_u8; 1024];
        let _ = stream.read(&mut buffer)?;
        thread::sleep(Duration::from_secs(3));
        io::Result::Ok(())
    });
    let mut options = loopback();
    options.timeout = Duration::from_millis(500);
    let outcome = send_one_click(&url(&format!("https://localhost:{port}/u")), &options).await;
    assert_eq!(
        outcome,
        OneClickOutcome::TimedOut {
            host: "localhost".to_owned()
        }
    );
    // A request that never connected leaves the server waiting: not
    // joined.
    drop(server);
}

// ---- Where the request may go (the app's own address rule) ---------------------

/// The app's address rule with `resolver` for names.
fn public_only(resolver: Arc<FixedResolver>) -> OneClickOptions {
    OneClickOptions::for_test(resolver, is_public_address)
}

#[tokio::test]
async fn a_name_on_the_local_network_is_never_connected_to() {
    for addresses in [
        &["10.0.0.1"][..],
        &["192.168.1.20"],
        &["127.0.0.1"],
        &["169.254.169.254"],
        &["fd00::1"],
        &["::ffff:192.168.1.1"],
        // One private address among public ones is enough to refuse.
        &["93.184.215.14", "10.0.0.1"],
    ] {
        let resolver = FixedResolver::new(addresses);
        let outcome = send_one_click(
            &url("https://lists.example/u/abc"),
            &public_only(resolver.clone()),
        )
        .await;
        assert_eq!(
            outcome,
            OneClickOutcome::LocalAddress {
                host: "lists.example".to_owned()
            },
            "{addresses:?}"
        );
        assert_eq!(resolver.asked(), ["lists.example"]);
    }
}

#[tokio::test]
async fn an_address_written_as_the_host_is_checked_too() {
    // A live loopback server: the request must not reach it.
    let listener = TcpListener::bind("127.0.0.1:0").expect("a loopback port");
    listener.set_nonblocking(true).expect("non-blocking");
    let port = listener.local_addr().expect("an address").port();
    for host in [
        format!("127.0.0.1:{port}"),
        format!("[::ffff:127.0.0.1]:{port}"),
        format!("[::1]:{port}"),
        "10.1.2.3".to_owned(),
        "[fe80::1]".to_owned(),
        "0x7f.1:8443".to_owned(),
    ] {
        let resolver = FixedResolver::new(&["93.184.215.14"]);
        let target = url(&format!("https://{host}/u"));
        let outcome = send_one_click(&target, &public_only(resolver.clone())).await;
        assert_eq!(
            outcome,
            OneClickOutcome::LocalAddress {
                host: target.host_str().expect("a host").to_owned()
            },
            "{host}"
        );
        // No name was looked up for an address.
        assert!(resolver.asked().is_empty(), "{host}");
    }
    assert_eq!(
        listener.accept().map(|_| ()).map_err(|error| error.kind()),
        Err(io::ErrorKind::WouldBlock),
        "nothing connected to the loopback server"
    );
}

#[tokio::test]
async fn only_an_https_address_without_credentials_is_sent_to() {
    for target in [
        "http://lists.example/u",
        "https://user:secret@lists.example/u",
        "ftp://lists.example/u",
    ] {
        let resolver = FixedResolver::new(&["93.184.215.14"]);
        let outcome = send_one_click(&url(target), &public_only(resolver.clone())).await;
        assert_eq!(outcome, OneClickOutcome::NotAllowed, "{target}");
        assert!(resolver.asked().is_empty(), "{target}");
    }
}

#[tokio::test]
async fn a_name_that_does_not_resolve_is_reported() {
    for resolver in [FixedResolver::failing(), FixedResolver::new(&[])] {
        let outcome = send_one_click(&url("https://lists.example/u"), &public_only(resolver)).await;
        assert_eq!(
            outcome,
            OneClickOutcome::NotFound {
                host: "lists.example".to_owned()
            }
        );
    }
}

/// A one-request HTTP proxy on the loopback interface: takes one
/// `CONNECT`, connects to its target, then relays both ways until either
/// side closes. Returns its port and, when done, the `CONNECT` request.
fn connect_proxy_once() -> (u16, thread::JoinHandle<io::Result<String>>) {
    use std::io::Write as _;

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("the proxy binds");
    let port = listener.local_addr().expect("its address").port();
    let proxy = thread::spawn(move || -> io::Result<String> {
        let (mut client, _) = listener.accept()?;
        let mut head = Vec::new();
        let mut byte = [0u8; 1];
        while !head.ends_with(b"\r\n\r\n") {
            if client.read(&mut byte)? == 0 {
                return Err(io::Error::other(
                    "the client closed before its request ended",
                ));
            }
            head.push(byte[0]);
        }
        let head = String::from_utf8_lossy(&head).into_owned();
        let target = head
            .strip_prefix("CONNECT ")
            .and_then(|rest| rest.split_whitespace().next())
            .ok_or_else(|| io::Error::other(format!("not a CONNECT: {head}")))?
            .to_owned();
        let mut upstream = std::net::TcpStream::connect(target)?;
        client.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")?;
        let (mut from_client, mut to_upstream) = (client.try_clone()?, upstream.try_clone()?);
        let up = thread::spawn(move || {
            let _ = io::copy(&mut from_client, &mut to_upstream);
            let _ = to_upstream.shutdown(std::net::Shutdown::Write);
        });
        let _ = io::copy(&mut upstream, &mut client);
        let _ = client.shutdown(std::net::Shutdown::Write);
        let _ = up.join();
        Ok(head)
    });
    (port, proxy)
}

/// Issue #649: behind a proxy, as a company network may require, the
/// request goes through it, even when this computer cannot look the
/// list's name up itself (the proxy does).
#[tokio::test]
async fn the_request_goes_through_a_configured_proxy() {
    let (port, server) = test_ca::serve_https_once(
        "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
    );
    let (proxy_port, proxy) = connect_proxy_once();
    test_ca::trust();
    let resolver = FixedResolver::failing();
    let options = OneClickOptions::for_test(resolver.clone(), is_public_address)
        .through_proxy(url(&format!("http://127.0.0.1:{proxy_port}")));
    let outcome = send_one_click(&url(&format!("https://localhost:{port}/u/abc")), &options).await;
    assert_eq!(
        outcome,
        OneClickOutcome::Accepted {
            host: "localhost".to_owned()
        }
    );
    assert_eq!(resolver.asked(), ["localhost"]);
    let connect = served(proxy).expect("the proxy relayed the request");
    assert!(
        connect.starts_with(&format!("CONNECT localhost:{port} HTTP/1.1\r\n")),
        "{connect}"
    );
    let request = served(server).expect("the list read the request");
    assert!(request.ends_with("List-Unsubscribe=One-Click"), "{request}");
}

/// Through a proxy the address check still applies to what this computer
/// looks up: a name it finds on the local network is never sent, and the
/// proxy is never asked.
#[tokio::test]
async fn through_a_proxy_a_name_found_on_the_local_network_is_still_refused() {
    let proxy = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("the proxy binds");
    proxy.set_nonblocking(true).expect("non-blocking");
    let proxy_port = proxy.local_addr().expect("its address").port();
    let options =
        OneClickOptions::for_test(FixedResolver::new(&["192.168.1.10"]), is_public_address)
            .through_proxy(url(&format!("http://127.0.0.1:{proxy_port}")));
    let outcome = send_one_click(&url("https://list.example.test/u/abc"), &options).await;
    assert_eq!(
        outcome,
        OneClickOutcome::LocalAddress {
            host: "list.example.test".to_owned()
        }
    );
    assert!(
        matches!(proxy.accept(), Err(error) if error.kind() == io::ErrorKind::WouldBlock),
        "the proxy was never asked"
    );
}

/// The client's resolver never looks the list's name up (so a direct
/// connection goes only to the checked addresses, and a name this
/// computer could not look up is never reached directly), but does look
/// up a proxy's name.
#[tokio::test]
async fn the_client_looks_up_a_proxy_but_never_the_list() {
    use std::str::FromStr as _;

    use reqwest::dns::Resolve as _;

    let resolver = ProxyLookupsOnly {
        target: Some("list.example.test".to_owned()),
    };
    let name = |text: &str| reqwest::dns::Name::from_str(text).expect("a name");
    assert!(resolver.resolve(name("List.Example.Test")).await.is_err());
    let proxy: Vec<SocketAddr> = resolver
        .resolve(name("localhost"))
        .await
        .expect("a proxy's name is looked up")
        .collect();
    assert!(
        proxy.iter().all(|address| address.ip().is_loopback()),
        "{proxy:?}"
    );
    assert!(!proxy.is_empty());
}

#[test]
fn the_app_checks_every_address_it_connects_to() {
    let options = OneClickOptions::default();
    assert!(!(options.allowed)(IpAddr::V4(Ipv4Addr::LOCALHOST)));
    assert!(!(options.allowed)(IpAddr::V4(Ipv4Addr::new(
        192, 168, 0, 1
    ))));
    assert!((options.allowed)(IpAddr::V4(Ipv4Addr::new(
        93, 184, 215, 14
    ))));
    assert_eq!(options.timeout, ONE_CLICK_TIMEOUT);
    // The proxy the environment names, as for Zmail's other connections.
    assert!(
        matches!(options.proxy, Proxy::System),
        "{:?}",
        options.proxy
    );
}
