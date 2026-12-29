//! [`S3Blobs`] against a small S3 server on this machine.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

use rda_base::time::secs;

use super::sign::{Signed, Signer};
use super::*;
use crate::{Blobs, StoreErrorKind, conformance};

const ACCESS_KEY: &str = "AKIAEXAMPLE";
const SECRET_KEY: &str = "secret/key+example";
const BUCKET: &str = "transcripts";

#[derive(Default)]
struct State {
    /// The time in seconds.
    now: i64,
    objects: BTreeMap<String, (Arc<Vec<u8>>, i64)>,
    uploads: HashMap<String, BTreeMap<usize, Vec<u8>>>,
    /// Answers to give instead of the next ones: a status and a code. With
    /// the status 0, that request is answered as usual.
    refusals: VecDeque<(u16, &'static str)>,
    /// Whether the next upload is completed, but answered with an error.
    lose_completion: bool,
    /// The method, path and query of every request.
    log: Vec<String>,
}

/// A server with one bucket, which answers as S3 does and checks every
/// signature.
#[derive(Clone)]
struct Server {
    address: String,
    state: Arc<Mutex<State>>,
}

struct Request {
    method: String,
    path: String,
    query: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

struct Answer {
    status: u16,
    headers: Vec<(&'static str, String)>,
    body: Arc<Vec<u8>>,
}

impl Answer {
    fn new(status: u16, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: Arc::new(body.into()),
        }
    }

    fn error(status: u16, code: &str) -> Self {
        let text = format!("<Error><Code>{code}</Code><Message>It &amp; that</Message></Error>");
        Self::new(status, text)
    }
}

/// `seconds` as in a `Date` header. Nobody reads the day of the week.
fn header_date(seconds: i64) -> String {
    let text = timestamp(Wall::from_unix_millis(seconds * 1000));
    let months = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month = months[text[4..6].parse::<usize>().unwrap() - 1];
    format!(
        "Mon, {} {month} {} {}:{}:{} GMT",
        &text[6..8],
        &text[..4],
        &text[9..11],
        &text[11..13],
        &text[13..15]
    )
}

/// `seconds` as in a listing.
fn list_date(seconds: i64) -> String {
    let text = timestamp(Wall::from_unix_millis(seconds * 1000));
    format!(
        "{}-{}-{}T{}:{}:{}.789Z",
        &text[..4],
        &text[4..6],
        &text[6..8],
        &text[9..11],
        &text[11..13],
        &text[13..15]
    )
}

fn decode(text: &str) -> String {
    let mut bytes = Vec::new();
    let mut rest = text.as_bytes();
    while let [first, tail @ ..] = rest {
        rest = tail;
        if *first == b'%' {
            let digits = std::str::from_utf8(&tail[..2]).unwrap();
            bytes.push(u8::from_str_radix(digits, 16).unwrap());
            rest = &tail[2..];
        } else {
            bytes.push(*first);
        }
    }
    String::from_utf8(bytes).unwrap()
}

impl Request {
    fn read(stream: &mut BufReader<TcpStream>) -> Option<Self> {
        let mut line = String::new();
        if stream.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let mut parts = line.split(' ');
        let method = parts.next()?.to_owned();
        let target = parts.next()?;
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        let (path, query) = (path.to_owned(), query.to_owned());
        let mut headers = BTreeMap::new();
        loop {
            line.clear();
            stream.read_line(&mut line).ok()?;
            let Some((name, value)) = line.trim_end().split_once(": ") else {
                break;
            };
            headers.insert(name.to_ascii_lowercase(), value.to_owned());
        }
        let length = headers.get("content-length");
        let length = length.map_or(0, |length| length.parse().unwrap());
        let mut body = vec![0; length];
        stream.read_exact(&mut body).ok()?;
        Some(Self {
            method,
            path,
            query,
            headers,
            body,
        })
    }

    /// Whether the signature is that of what arrived.
    fn is_signed(&self) -> bool {
        let signer = Signer {
            access_key: ACCESS_KEY.into(),
            secret_key: SECRET_KEY.into(),
            region: "us-east-1".into(),
        };
        let headers: Vec<_> = self
            .headers
            .iter()
            .filter(|(name, _)| *name == "host" || name.starts_with("x-amz-"))
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        let expected = signer.authorization(
            &Signed {
                method: &self.method,
                path: &self.path,
                query: &self.query,
                headers: &headers,
                body_hash: &hex(&sha256(&self.body)),
            },
            &self.headers["x-amz-date"],
        );
        self.headers.get("authorization") == Some(&expected)
    }
}

impl Server {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let server = Self {
            address: format!("http://{}", listener.local_addr().unwrap()),
            state: Arc::default(),
        };
        server.state.lock().unwrap().now = 1_700_000_000;
        let running = server.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let server = running.clone();
                thread::spawn(move || server.serve(stream.unwrap()));
            }
        });
        server
    }

    /// A store in the bucket, with parts of `part_len` bytes.
    fn store(&self, prefix: &str, part_len: usize) -> S3Blobs {
        let mut store = S3Blobs::builder(BUCKET, ACCESS_KEY, SECRET_KEY)
            .endpoint(&self.address)
            .prefix(prefix)
            .build()
            .unwrap();
        let inner = Arc::get_mut(&mut store.0).unwrap();
        inner.part_len = part_len;
        inner.first_pause = ms(1);
        store
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn refuse(&self, times: usize, status: u16, code: &'static str) {
        let refusals = std::iter::repeat_n((status, code), times);
        self.state().refusals.extend(refusals);
    }

    fn serve(&self, stream: TcpStream) {
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);
        while let Some(request) = Request::read(&mut reader) {
            let (answer, now) = {
                let mut state = self.state();
                (state.answer(&request), state.now)
            };
            let mut head = format!(
                "HTTP/1.1 {} X\r\ndate: {}\r\n",
                answer.status,
                header_date(now)
            );
            for (name, value) in &answer.headers {
                head.push_str(&format!("{name}: {value}\r\n"));
            }
            head.push_str(&format!("content-length: {}\r\n\r\n", answer.body.len()));
            let body: &[u8] = if request.method == "HEAD" {
                &[]
            } else {
                &answer.body
            };
            // The client may have had enough.
            if writer.write_all(head.as_bytes()).is_err() || writer.write_all(body).is_err() {
                return;
            }
        }
    }
}

impl State {
    fn answer(&mut self, request: &Request) -> Answer {
        let Request { method, path, .. } = request;
        self.log.push(format!("{method} {path}?{}", request.query));
        let refusal = self.refusals.pop_front();
        if let Some((status, code)) = refusal.filter(|(status, _)| *status != 0) {
            return Answer::error(status, code);
        }
        // The answer of S3 to a body of unknown length.
        let has_body = method == "PUT" || method == "POST";
        if has_body && !request.headers.contains_key("content-length") {
            return Answer::error(411, "MissingContentLength");
        }
        if !request.is_signed() {
            return Answer::error(403, "SignatureDoesNotMatch");
        }
        let query: HashMap<String, String> = request
            .query
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .map(|(name, value)| (decode(name), decode(value)))
            .collect();
        let path = decode(path);
        let Some(key) = path.strip_prefix(&format!("/{BUCKET}")) else {
            return Answer::error(404, "NoSuchBucket");
        };
        let Some(key) = key.strip_prefix('/') else {
            return match method.as_str() {
                "HEAD" => Answer::new(200, ""),
                _ => self.list(&query),
            };
        };
        let now = self.now;
        match (method.as_str(), query.get("uploadId")) {
            ("POST", None) => {
                let id = format!("id<{}>", self.uploads.len());
                let text = format!("<UploadId>{}</UploadId>", xml::escape(&id));
                self.uploads.insert(id, BTreeMap::new());
                Answer::new(200, text)
            }
            ("PUT", Some(id)) => {
                let number = query["partNumber"].parse().unwrap();
                let parts = self.uploads.get_mut(id).unwrap();
                parts.insert(number, request.body.clone());
                let mut answer = Answer::new(200, "");
                answer.headers.push(("etag", format!("\"tag-{number}\"")));
                answer
            }
            ("POST", Some(id)) => {
                let body = String::from_utf8(request.body.clone()).unwrap();
                let Some(parts) = self.uploads.remove(id) else {
                    return Answer::error(404, "NoSuchUpload");
                };
                let named: Vec<_> = xml::elements(&body, "Part").collect();
                let expected: Vec<_> = parts
                    .keys()
                    .map(|n| {
                        format!("<PartNumber>{n}</PartNumber><ETag>&quot;tag-{n}&quot;</ETag>")
                    })
                    .collect();
                assert_eq!(named, expected);
                let whole: Vec<u8> = parts.into_values().flatten().collect();
                self.objects.insert(key.to_owned(), (Arc::new(whole), now));
                if std::mem::take(&mut self.lose_completion) {
                    return Answer::error(503, "SlowDown");
                }
                Answer::new(200, "<CompleteMultipartUploadResult/>")
            }
            ("DELETE", Some(id)) => {
                self.uploads.remove(id);
                Answer::new(204, "")
            }
            ("PUT", None) => {
                let blob = Arc::new(request.body.clone());
                self.objects.insert(key.to_owned(), (blob, now));
                Answer::new(200, "")
            }
            ("DELETE", None) => {
                self.objects.remove(key);
                Answer::new(204, "")
            }
            _ => match self.objects.get(key) {
                Some((blob, written_at)) => Answer {
                    status: 200,
                    headers: vec![("last-modified", header_date(*written_at))],
                    body: Arc::clone(blob),
                },
                None => Answer::error(404, "NoSuchKey"),
            },
        }
    }

    fn list(&self, query: &HashMap<String, String>) -> Answer {
        let after = query.get("start-after").map_or("", String::as_str);
        let limit: usize = query["max-keys"].parse().unwrap();
        let mut found = self
            .objects
            .iter()
            .filter(|(key, _)| key.starts_with(&query["prefix"]) && key.as_str() > after);
        let mut text = String::new();
        for (key, (blob, written_at)) in found.by_ref().take(limit) {
            text.push_str(&format!(
                "<Contents><Key>{}</Key><LastModified>{}</LastModified><Size>{}</Size></Contents>",
                xml::escape(key),
                list_date(*written_at),
                blob.len()
            ));
        }
        let more = found.next().is_some();
        let text =
            format!("<ListBucketResult><IsTruncated>{more}</IsTruncated>{text}</ListBucketResult>");
        Answer::new(200, text)
    }
}

#[tokio::test]
async fn it_passes_the_conformance_suite() {
    for (prefix, part_len) in [("", PART_LEN), ("bots/one/", 300_000)] {
        let server = Server::start();
        let store = server.store(prefix, part_len);
        conformance::blobs(&store, |by| {
            let server = server.clone();
            async move {
                server.state().now += i64::try_from(by.as_secs()).unwrap();
            }
        })
        .await;
        let state = server.state();
        assert!(state.objects.keys().all(|key| key.starts_with(prefix)));
    }
}

#[tokio::test]
async fn a_dropped_writer_deletes_its_parts() {
    let server = Server::start();
    let store = server.store("", 10);
    let mut writer = store.create("a").await.unwrap();
    writer.write(vec![1; 10]).await.unwrap();
    assert!(
        server.state().log.is_empty(),
        "one part may be all there is"
    );
    writer.write(vec![2; 25]).await.unwrap();
    assert_eq!(server.state().uploads["id<0>"].len(), 3);
    drop(writer);
    // The parts are deleted in a task of their own.
    for _ in 0..500 {
        if server.state().uploads.is_empty() {
            break;
        }
        RealClock::new().sleep(ms(10)).await;
    }
    let state = server.state();
    assert!(state.uploads.is_empty() && state.objects.is_empty());
    assert!(
        state
            .log
            .last()
            .unwrap()
            .starts_with("DELETE /transcripts/a?uploadId=")
    );
}

#[tokio::test]
async fn passing_errors_are_tried_again() {
    let server = Server::start();
    let blobs = Blobs::new(Arc::new(server.store("", PART_LEN)));
    server.refuse(3, 503, "SlowDown");
    blobs.put("a", "kept").await.unwrap();
    assert_eq!(server.state().log.len(), 4);

    server.refuse(4, 500, "InternalError");
    let error = blobs.get("a").await.unwrap_err();
    assert_eq!(error.kind(), StoreErrorKind::Unavailable);
    assert_eq!(error.message(), "S3: It & that (status 500 InternalError)");
    assert_eq!(blobs.get("a").await.unwrap().unwrap(), b"kept");

    // Nobody listens there.
    let free = TcpListener::bind("127.0.0.1:0").unwrap().local_addr();
    let gone = Server {
        address: format!("http://{}", free.unwrap()),
        state: Arc::default(),
    };
    let error = gone.store("", PART_LEN).info("a").await.unwrap_err();
    assert_eq!(error.kind(), StoreErrorKind::Unavailable);
}

#[tokio::test]
async fn refusals_say_what_to_change() {
    let server = Server::start();
    let store = server.store("", PART_LEN);
    for (status, code, advice) in [
        (403, "InvalidAccessKeyId", "access key does not exist"),
        (403, "SignatureDoesNotMatch", "secret key is not that"),
        (403, "RequestTimeTooSkewed", "clock of this machine"),
        (403, "AccessDenied", "give it the rights"),
        (404, "NoSuchBucket", "there is no bucket \"transcripts\""),
        (301, "PermanentRedirect", "another region"),
    ] {
        server.refuse(1, status, code);
        let error = store.open("a").await.map(drop).unwrap_err();
        assert_eq!(error.kind(), StoreErrorKind::Invalid, "{code}");
        let message = error.message();
        assert!(
            message.contains(advice) && message.contains(code),
            "{message}"
        );
        assert!(!message.contains(SECRET_KEY));
    }
    let error = store
        .0
        .explain(StatusCode::BAD_REQUEST, Some("eu-west-1"), "");
    assert!(error.message().contains("region eu-west-1"), "{error}");
}

#[tokio::test]
async fn an_error_after_a_good_status_is_seen() {
    let server = Server::start();
    let store = server.store("", 1);
    let mut writer = store.create("a").await.unwrap();
    writer.write(b"abc".to_vec()).await.unwrap();
    // The last part goes through, the request that joins them does not.
    server.refuse(1, 0, "");
    server.refuse(4, 200, "InternalError");
    let error = writer.finish().await.unwrap_err();
    assert_eq!(error.kind(), StoreErrorKind::Unavailable);
    assert!(error.message().contains("InternalError"), "{error}");
    assert_eq!(store.info("a").await.unwrap(), None);

    // Passing ones do not cost the upload.
    let mut writer = store.create("a").await.unwrap();
    writer.write(b"abc".to_vec()).await.unwrap();
    server.refuse(1, 0, "");
    server.refuse(3, 200, "InternalError");
    assert_eq!(writer.finish().await.unwrap().size, 3);
}

#[tokio::test]
async fn an_upload_whose_last_answer_is_lost_succeeds() {
    let server = Server::start();
    let store = server.store("", 1);
    for _ in 0..2 {
        let mut writer = store.create("a").await.unwrap();
        writer.write(b"abc".to_vec()).await.unwrap();
        server.state().lose_completion = true;
        let info = writer.finish().await.unwrap();
        assert_eq!(store.info("a").await.unwrap(), Some(info));
    }

    // Without the blob it is a failure.
    let mut writer = store.create("b").await.unwrap();
    writer.write(b"abc".to_vec()).await.unwrap();
    server.refuse(1, 0, "");
    server.refuse(1, 503, "SlowDown");
    server.refuse(1, 404, "NoSuchUpload");
    let error = writer.finish().await.unwrap_err();
    assert_eq!(error.kind(), StoreErrorKind::Unavailable);
    assert!(error.message().contains("write it again"), "{error}");
}

#[tokio::test]
async fn dropping_an_unfinished_finish_deletes_the_parts() {
    let server = Server::start();
    let store = server.store("", 1);
    let mut writer = store.create("a").await.unwrap();
    writer.write(b"abc".to_vec()).await.unwrap();
    // Joining the parts fails until the caller gives up.
    server.refuse(1, 0, "");
    server.refuse(1000, 503, "SlowDown");
    let mut finish = writer.finish();
    let joining = |log: &[String]| {
        log.iter()
            .any(|line| line.contains("POST") && line.contains("uploadId="))
    };
    poll_fn(|cx| {
        assert!(finish.as_mut().poll(cx).is_pending());
        if joining(&server.state().log) {
            Poll::Ready(())
        } else {
            cx.waker().wake_by_ref();
            Poll::Pending
        }
    })
    .await;
    server.state().refusals.clear();
    drop(finish);
    for _ in 0..500 {
        if server.state().uploads.is_empty() {
            return;
        }
        RealClock::new().sleep(ms(10)).await;
    }
    panic!("the parts are still there");
}

#[tokio::test]
async fn a_stalled_request_is_sent_again() {
    let server = Server::start();
    let store = server.store("", PART_LEN);
    server.refuse(1, 400, "RequestTimeout");
    let mut writer = store.create("a").await.unwrap();
    writer.write(b"kept".to_vec()).await.unwrap();
    assert_eq!(writer.finish().await.unwrap().size, 4);
    server.refuse(1, 400, "InvalidArgument");
    let error = store.open("a").await.map(drop).unwrap_err();
    assert_eq!(error.kind(), StoreErrorKind::Invalid);
    assert_eq!(server.state().log.len(), 3);
}

#[tokio::test]
async fn keys_that_are_no_names_are_not_listed() {
    let server = Server::start();
    let store = server.store("bot/", PART_LEN);
    {
        let mut state = server.state();
        for key in ["bot/", "bot/a//b", "bot/folder/", "bot/x", "bots", "other"] {
            let blob = (Arc::new(Vec::new()), 0);
            state.objects.insert(key.to_owned(), blob);
        }
    }
    let listed = store.list("", None, 1).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(&*listed[0].name, "x");
    assert_eq!(server.state().log.len(), 2, "one key, then a whole page");
    assert_eq!(listed[0].written_at, Wall::from_unix_millis(0));
    assert_eq!(store.list("", Some("x"), 10).await.unwrap(), []);
    assert_eq!(
        store.now().await.unwrap(),
        Wall::from_unix_millis(1_700_000_000_000)
    );
    let age = secs(1);
    let blobs = Blobs::new(Arc::new(store));
    assert_eq!(blobs.delete_older_than("", age).await.unwrap(), 1);
}

#[test]
fn addresses_follow_the_settings() {
    let build = |bucket: &str, endpoint: Option<&str>| {
        let mut builder = S3Blobs::builder(bucket, "key", "secret").region("eu-central-1");
        if let Some(endpoint) = endpoint {
            builder = builder.endpoint(endpoint);
        }
        builder.build().map(|store| {
            let inner = store.0;
            format!("{} {} {}", inner.origin, inner.host, inner.root)
        })
    };
    assert_eq!(
        build("logs", None).unwrap(),
        "https://logs.s3.eu-central-1.amazonaws.com logs.s3.eu-central-1.amazonaws.com "
    );
    assert_eq!(
        build("my.logs", None).unwrap(),
        "https://s3.eu-central-1.amazonaws.com s3.eu-central-1.amazonaws.com /my.logs"
    );
    assert_eq!(
        build("logs", Some("http://localhost:9000/")).unwrap(),
        "http://localhost:9000 localhost:9000 /logs"
    );
    for (bucket, endpoint) in [
        ("", None),
        ("s3://logs", None),
        ("..", None),
        ("logs", Some("s3.example.com")),
        ("logs", Some("https://s3.example.com/logs")),
        ("logs", Some("https://key:hidden@s3.example.com")),
    ] {
        let error = build(bucket, endpoint).unwrap_err();
        assert_eq!(
            error.kind(),
            StoreErrorKind::Invalid,
            "{bucket} {endpoint:?}"
        );
        assert!(!error.to_string().contains("hidden"));
    }
    let builder = || S3Blobs::builder("logs", "key", "secret");
    assert!(builder().prefix("/a").build().is_err());
    assert!(builder().prefix("a//").build().is_err());
    assert!(builder().part_size(1024).build().is_err());
    assert!(builder().region("eu central").build().is_err());
    assert!(builder().session_token("a b").build().is_err());
    assert!(!format!("{:?}", builder()).contains("secret"));
}

#[test]
fn the_variables_of_other_tools_are_read() {
    let read = |variables: &[(&str, &str)]| {
        let variables: HashMap<String, String> = variables
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        S3Blobs::from_variables("logs".into(), move |name| variables.get(name).cloned())
    };
    let key = [
        ("AWS_ACCESS_KEY_ID", "key"),
        ("AWS_SECRET_ACCESS_KEY", " secret\n"),
    ];
    let builder = read(&key).unwrap();
    assert_eq!(builder.secret_key, "secret");
    assert_eq!((builder.region, builder.endpoint), (None, None));

    let mut all = key.to_vec();
    all.extend([
        ("AWS_REGION", ""),
        ("AWS_DEFAULT_REGION", "eu-west-1"),
        ("AWS_ENDPOINT_URL", "https://one.example"),
        ("AWS_ENDPOINT_URL_S3", "https://two.example"),
        ("AWS_SESSION_TOKEN", "token"),
    ]);
    let builder = read(&all).unwrap();
    assert_eq!(builder.region.as_deref(), Some("eu-west-1"));
    assert_eq!(builder.endpoint.as_deref(), Some("https://two.example"));
    assert_eq!(builder.session_token.as_deref(), Some("token"));

    let error = read(&key[..1]).unwrap_err();
    assert!(error.message().contains("AWS_SECRET_ACCESS_KEY"), "{error}");
}
