use std::io::{Read, Write};
use std::net::TcpListener;

use super::*;

fn check(policy: &FetchPolicy, url: &str) -> Result<(), FetchError> {
    policy.check(&Url::parse(url).unwrap())
}

#[test]
fn only_plain_https_links_to_allowed_hosts_pass() {
    let policy = FetchPolicy::hosts(["Example.com", "*.example.org"]);
    for url in [
        "https://example.com/a.mp3",
        "https://EXAMPLE.com:443/a.mp3",
        "https://example.com./a.mp3",
        "https://files.example.org/",
        "https://a.b.example.org/",
    ] {
        assert!(check(&policy, url).is_ok(), "{url}");
    }
    for url in [
        "https://www.example.com/",
        "https://example.com.evil.test/",
        "https://example.org/",
        "https://badexample.org/",
        "https://evil.test/#example.com",
        "https://evil.test\\@example.com/",
    ] {
        assert!(
            matches!(check(&policy, url), Err(FetchError::HostNotAllowed { .. })),
            "{url}"
        );
    }
    for url in [
        "http://example.com/",
        "file:///etc/passwd",
        "ftp://example.com/",
        "https://example.com:8443/",
        "https://example.com:22/",
        "https://user@example.com/",
        "https://user:secret@example.com/",
    ] {
        assert!(
            matches!(check(&policy, url), Err(FetchError::InvalidUrl(_))),
            "{url}"
        );
    }
    let cdn = FetchPolicy::default();
    assert!(
        check(
            &cdn,
            "https://cdn.discordapp.com/attachments/1/2/a.mp3?ex=1"
        )
        .is_ok()
    );
    assert!(check(&cdn, "https://example.com/").is_err());
}

#[test]
fn addresses_of_private_networks_are_refused_however_they_are_written() {
    let policy = FetchPolicy::any_public_host();
    for host in [
        "127.0.0.1",
        "127.1",
        "2130706433",
        "0x7f000001",
        "0177.0.0.1",
        "0.0.0.0",
        "10.1.2.3",
        "172.16.0.1",
        "172.31.255.255",
        "192.168.1.1",
        "169.254.169.254",
        "100.64.0.1",
        "192.0.0.1",
        "198.18.0.1",
        "224.0.0.1",
        "255.255.255.255",
        "[::]",
        "[::1]",
        "[::ffff:127.0.0.1]",
        "[::ffff:a9fe:a9fe]",
        "[::127.0.0.1]",
        "[64:ff9b::10.0.0.1]",
        "[2002:7f00:1::]",
        "[2001::1]",
        "[2001:db8::1]",
        "[fc00::1]",
        "[fd00:ec2::254]",
        "[fe80::1]",
        "[ff02::1]",
    ] {
        assert!(
            matches!(
                check(&policy, &format!("https://{host}/")),
                Err(FetchError::PrivateAddress)
            ),
            "{host}"
        );
    }
    for host in [
        "1.1.1.1",
        "172.32.0.1",
        "100.128.0.1",
        "[2606:4700:4700::1111]",
        "[64:ff9b::1.1.1.1]",
    ] {
        assert!(
            check(&policy, &format!("https://{host}/")).is_ok(),
            "{host}"
        );
    }
}

#[tokio::test]
async fn names_of_private_addresses_are_refused_when_they_are_resolved() {
    let fetcher = Fetcher::new(FetchPolicy::any_public_host()).unwrap();
    let error = fetcher.get("https://localhost/").await.unwrap_err();
    assert!(matches!(error, FetchError::PrivateAddress), "{error:?}");
    assert!(matches!(
        fetcher.get("not a link").await,
        Err(FetchError::InvalidUrl(_))
    ));
}

/// Answers each connection with the next of `answers`; returns its URL.
fn server(answers: Vec<String>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for answer in answers {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut part = [0; 1024];
            while !request.ends_with(b"\r\n\r\n") {
                let count = stream.read(&mut part).unwrap();
                if count == 0 {
                    break;
                }
                request.extend_from_slice(&part[..count]);
            }
            let _ = stream.write_all(answer.as_bytes());
        }
    });
    url
}

fn answer(head: &str, body: &str) -> String {
    format!("HTTP/1.1 {head}\r\nConnection: close\r\n\r\n{body}")
}

fn local(max_bytes: usize) -> Fetcher {
    let mut policy = FetchPolicy::any_public_host().max_bytes(max_bytes);
    policy.local = true;
    Fetcher::new(policy).unwrap()
}

#[tokio::test]
async fn files_are_downloaded_up_to_the_limit() {
    let url = server(vec![
        answer("200 OK\r\nContent-Length: 5", "hello"),
        answer("200 OK\r\nContent-Length: 6", "hello!"),
        // Without a length, the size shows while it is read.
        answer("200 OK", "hello!"),
        answer("404 Not Found", ""),
    ]);
    let fetcher = local(5);
    assert_eq!(&fetcher.get(&url).await.unwrap()[..], b"hello");
    for _ in 0..2 {
        let error = fetcher.get(&url).await.unwrap_err();
        assert!(matches!(error, FetchError::TooLarge { limit: 5 }));
    }
    assert!(matches!(
        fetcher.get(&url).await,
        Err(FetchError::Status(404))
    ));
}

#[tokio::test]
async fn redirects_are_followed_a_few_times_and_checked() {
    let to = |place: &str| answer(&format!("302 Found\r\nLocation: {place}"), "");
    let fetcher = local(100);
    let url = server(vec![to("/a"), to("/b"), to("/c"), answer("200 OK", "end")]);
    assert_eq!(&fetcher.get(&url).await.unwrap()[..], b"end");

    let url = server((0..5).map(|_| to("/again")).collect());
    assert!(matches!(
        fetcher.get(&url).await,
        Err(FetchError::TooManyRedirects)
    ));

    // Checked like the first link.
    let url = server(vec![to("http://user@127.0.0.1/")]);
    assert!(matches!(
        fetcher.get(&url).await,
        Err(FetchError::InvalidUrl(_))
    ));
}

#[tokio::test]
async fn a_silent_server_does_not_hold_the_download() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let mut policy = FetchPolicy::any_public_host().timeout(Duration::from_millis(200));
    policy.local = true;
    let error = Fetcher::new(policy).unwrap().get(&url).await.unwrap_err();
    assert_eq!(error.to_string(), "the download took too long");
}

#[tokio::test]
async fn a_stream_is_read_piece_by_piece_without_a_size_limit() {
    let url = server(vec![
        "HTTP/1.1 302 Found\r\nLocation: /live\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            .to_owned(),
        answer("200 OK\r\nContent-Type: audio/mpeg", &"x".repeat(100_000)),
    ]);
    let mut stream = local(10).open(&url).await.unwrap();
    assert_eq!(stream.content_type(), Some("audio/mpeg"));
    assert!(stream.url().starts_with("http://"), "{}", stream.url());
    assert_eq!(stream.content_length(), None);
    let mut length = 0;
    while let Some(piece) = stream.next().await.unwrap() {
        length += piece.len();
    }
    assert_eq!(length, 100_000);

    let missing = server(vec![answer("404 Not Found", "")]);
    let error = local(10).open(&missing).await.unwrap_err();
    assert!(matches!(error, FetchError::Status(404)), "{error:?}");
    let error = Fetcher::new(FetchPolicy::discord_cdn())
        .unwrap()
        .open("https://example.com/live")
        .await
        .unwrap_err();
    assert!(matches!(error, FetchError::HostNotAllowed { .. }));
}

#[tokio::test]
async fn a_stream_that_falls_silent_is_given_up() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let (close, closed) = std::sync::mpsc::channel::<()>();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let _ = stream.read(&mut [0; 1024]);
        let _ = stream.write_all(answer("200 OK", "start").as_bytes());
        let _ = closed.recv();
    });
    let mut policy = FetchPolicy::any_public_host().timeout(Duration::from_millis(300));
    policy.local = true;
    let mut stream = Fetcher::new(policy).unwrap().open(&url).await.unwrap();
    assert_eq!(stream.next().await.unwrap().unwrap(), "start");
    let error = stream.next().await.unwrap_err();
    assert_eq!(error.to_string(), "the download took too long");
    drop(close);
}

/// A fetcher for `example.com` and `other.test` that a function answers.
fn made(answers: impl FetchAnswers) -> Fetcher {
    let policy = FetchPolicy::hosts(["example.com", "other.test"]).max_bytes(20);
    Fetcher::answered_by(policy, answers)
}

#[tokio::test]
async fn a_request_asks_whether_the_file_has_changed() {
    let fetcher = made(
        |request: &WebRequest| match request.header("If-None-Match") {
            Some("\"v2\"") => WebResponse::new(304, "").with_header("etag", "\"v2\""),
            _ => WebResponse::new(200, "the feed")
                .with_header("etag", "\"v2\"")
                .with_header("last-modified", "Thu, 01 Jan 2026 00:00:00 GMT"),
        },
    );
    let link = "https://example.com/feed";
    let first = fetcher
        .request(link)
        .if_none_match(None)
        .send()
        .await
        .unwrap();
    assert_eq!((first.status(), &first.body()[..]), (200, &b"the feed"[..]));
    assert_eq!(first.last_modified(), Some("Thu, 01 Jan 2026 00:00:00 GMT"));
    let again = fetcher.request(link).if_none_match(first.etag());
    let again = again.send().await.unwrap();
    assert!(again.is_not_modified() && again.body().is_empty());
    assert_eq!(again.url(), link);
    // `get` still wants the file.
    assert_eq!(&fetcher.get(link).await.unwrap()[..], b"the feed");
    let mut stream = fetcher.open(link).await.unwrap();
    assert_eq!(&stream.next().await.unwrap().unwrap()[..], b"the feed");
    assert!(stream.next().await.unwrap().is_none());
}

#[tokio::test]
async fn an_error_status_is_an_answer_with_its_headers() {
    let fetcher =
        made(|_: &WebRequest| WebResponse::new(503, "busy").with_header("Retry-After", "120"));
    let link = "https://example.com/feed";
    let answer = fetcher.request(link).send().await.unwrap();
    assert_eq!(answer.status(), 503);
    assert_eq!(answer.retry_after(), Some(Duration::from_secs(120)));
    assert_eq!(&answer.into_body()[..], b"busy");
    assert!(matches!(
        fetcher.get(link).await,
        Err(FetchError::Status(503))
    ));
    assert!(matches!(
        fetcher.open(link).await,
        Err(FetchError::Status(503))
    ));
    let send =
        async |name: &str, value: &str| fetcher.request(link).header(name, value).send().await;
    let bad = send("X-Key", "two\nlines").await.unwrap_err();
    assert!(
        matches!(&bad, FetchError::InvalidHeader { name: Some(name) } if name == "x-key"),
        "{bad:?}"
    );
    let swapped = send("Bearer secret", "Authorization").await.unwrap_err();
    assert!(matches!(swapped, FetchError::InvalidHeader { name: None }));
    assert!(!format!("{swapped} {swapped:?}").contains("secret"));
}

#[tokio::test]
async fn a_made_connection_can_fail() {
    let fetcher = made(|_: &WebRequest| WebResponse::failed(TransportErrorKind::Timeout));
    let error = fetcher.get("https://example.com/").await.unwrap_err();
    assert!(
        matches!(&error, FetchError::Transport(error) if error.kind() == TransportErrorKind::Timeout),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_key_stays_with_its_host_and_the_policy_still_applies() {
    let fetcher = made(|request: &WebRequest| {
        let key = request.header("x-key").unwrap_or("none").to_owned();
        match request.url.as_str() {
            "https://example.com/a" => WebResponse::new(302, "").with_header("Location", "/b"),
            "https://example.com/b" => WebResponse::new(200, key),
            "https://example.com/out" => {
                WebResponse::new(302, "").with_header("Location", "https://other.test/")
            }
            "https://example.com/in" => {
                WebResponse::new(302, "").with_header("Location", "https://127.0.0.1/")
            }
            "https://example.com/large" => WebResponse::new(200, vec![0; 21]),
            _ => WebResponse::new(200, key),
        }
    });
    let ask = async |path: &str| {
        let link = format!("https://example.com/{path}");
        fetcher.request(link).header("X-Key", "secret").send().await
    };
    assert_eq!(&ask("a").await.unwrap().into_body()[..], b"secret");
    assert_eq!(&ask("out").await.unwrap().into_body()[..], b"none");
    let refused = ask("in").await;
    assert!(matches!(refused, Err(FetchError::HostNotAllowed { .. })));
    let large = ask("large").await;
    assert!(matches!(large, Err(FetchError::TooLarge { limit: 20 })));
    let request = fetcher
        .request("https://example.com/")
        .header("X-Key", "secret");
    assert!(!format!("{request:?}").contains("secret"));
}

#[tokio::test]
async fn the_debug_output_of_a_download_has_no_contents() {
    let fetcher = made(|_: &WebRequest| {
        WebResponse::new(200, "private text").with_header("Set-Cookie", "session-value")
    });
    let request = fetcher
        .request("https://example.com/v1?key=query-value")
        .header("X-Key", "header-value");
    let shown = format!("{request:?}");
    assert!(shown.contains("https://example.com/v1"), "{shown}");
    assert!(shown.contains("x-key"), "{shown}");
    let answer = request.send().await.unwrap();
    assert_eq!(answer.body().as_ref(), b"private text");
    let shown = shown + &format!("{answer:?}");
    assert!(shown.contains("body_bytes: 12"), "{shown}");
    for hidden in [
        "query-value",
        "header-value",
        "session-value",
        "private text",
    ] {
        assert!(!shown.contains(hidden), "{hidden}: {shown}");
    }
}

#[tokio::test]
async fn a_moved_file_still_answers_whether_it_has_changed() {
    let fetcher = made(|request: &WebRequest| {
        if request.url.starts_with("https://example.com/") {
            return WebResponse::new(302, "").with_header("Location", "https://other.test/feed");
        }
        assert_eq!(request.header("accept"), Some("text/xml"));
        assert_eq!(request.header("authorization"), None);
        match (
            request.header("if-none-match"),
            request.header("if-modified-since"),
        ) {
            (Some("\"v2\""), Some("Thu, 01 Jan 2026 00:00:00 GMT")) => WebResponse::new(304, ""),
            _ => WebResponse::new(200, "the feed"),
        }
    });
    let answer = fetcher
        .request("https://example.com/feed")
        .if_none_match(Some("\"v2\""))
        .if_modified_since(Some("Thu, 01 Jan 2026 00:00:00 GMT"))
        .header("Accept", "text/xml")
        .header("Authorization", "secret")
        .send()
        .await
        .unwrap();
    assert!(answer.is_not_modified(), "{}", answer.status());
}

#[tokio::test]
async fn get_names_the_status_of_a_large_error_page() {
    let fetcher = made(|_: &WebRequest| WebResponse::new(404, vec![b'x'; 21]));
    let error = fetcher.get("https://example.com/gone").await.unwrap_err();
    assert!(matches!(error, FetchError::Status(404)), "{error:?}");
}

#[test]
fn hosts_may_be_written_with_letters_beyond_ascii() {
    let policy = FetchPolicy::hosts(["M\u{fc}ller.example", "*.b\u{fc}cher.example"]);
    for url in [
        "https://m\u{fc}ller.example/",
        "https://xn--mller-kva.example/",
        "https://neu.b\u{fc}cher.example/",
    ] {
        assert!(check(&policy, url).is_ok(), "{url}");
    }
    assert!(check(&policy, "https://muller.example/").is_err());
}
