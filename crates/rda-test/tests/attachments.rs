//! Downloading attachments through the bot's HTTP client: the CDN link
//! is fetched without the bot token, and sizes are capped.

use std::sync::{Arc, Mutex};

use bytes::Bytes;
use rda::ext::AttachmentExt as _;
use rda_base::rt::BoxFuture;
use rda_base::time::Wall;
use rda_http::builders::upload::Upload;
use rda_http::client::Http;
use rda_http::transport::{Transport, TransportError};
use rda_model::message::Attachment;
use rda_model::secret::Token;
use rda_rt::test::TestClock;
use rda_rt::tokio::{TaskTracker, TokioRuntime};

const URL: &str =
    "https://cdn.discordapp.com/attachments/1/2/notes.txt?ex=65d903de&is=65c68ede&hm=24&";

/// A CDN that answers every request with one status and body, and keeps
/// the requests.
struct Cdn {
    status: u16,
    body: &'static [u8],
    requests: Mutex<Vec<http::Request<Bytes>>>,
}

impl Cdn {
    fn new(status: u16, body: &'static [u8]) -> Arc<Self> {
        Arc::new(Self {
            status,
            body,
            requests: Mutex::new(Vec::new()),
        })
    }

    fn count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

impl Transport for Cdn {
    fn send(
        &self,
        request: http::Request<Bytes>,
    ) -> BoxFuture<'static, Result<http::Response<Bytes>, TransportError>> {
        self.requests.lock().unwrap().push(request);
        let response = http::Response::builder()
            .status(self.status)
            .body(Bytes::from_static(self.body))
            .unwrap();
        Box::pin(async move { Ok(response) })
    }
}

fn client(cdn: &Arc<Cdn>) -> Http {
    let runtime = TokioRuntime::new(TaskTracker::new());
    let (http, _task) = Http::builder(Token::new("abc.def").unwrap())
        .transport(cdn.clone())
        .build(
            &runtime,
            Arc::new(TestClock::new(Wall::from_unix_millis(0))),
        )
        .unwrap();
    http
}

fn json(url: &str, size: u64) -> Vec<u8> {
    format!(
        r#"{{"id": "2", "filename": "notes.txt", "size": {size}, "url": "{url}",
        "proxy_url": "https://media.discordapp.net/attachments/1/2/notes.txt"}}"#
    )
    .into_bytes()
}

fn attachment(url: &str, size: u64) -> Attachment {
    rda_model::json::from_slice(&mut json(url, size)).unwrap()
}

#[tokio::test(start_paused = true)]
async fn an_attachment_downloads_without_the_token() {
    let cdn = Cdn::new(200, b"hello");
    let http = client(&cdn);
    let file = attachment(URL, 5);

    assert_eq!(file.bytes(&http).await.unwrap(), b"hello");

    let requests = cdn.requests.lock().unwrap();
    assert_eq!(requests[0].uri().to_string(), URL);
    assert!(
        requests[0].headers().get("authorization").is_none(),
        "the bot token never goes to the CDN"
    );
}

#[tokio::test(start_paused = true)]
async fn sizes_are_capped() {
    let cdn = Cdn::new(200, b"hello");
    let http = client(&cdn);

    // The body is larger than the declared size.
    let error = attachment(URL, 3).bytes(&http).await.unwrap_err();
    assert!(error.is_user(), "{error}");
    assert_eq!(cdn.count(), 1);
    // A cap below the declared size sends nothing.
    let error = attachment(URL, 5)
        .bytes(&http)
        .max_size(4)
        .await
        .unwrap_err();
    assert!(error.is_user());
    assert_eq!(cdn.count(), 1);
    // Without a cap, one that not everybody could send is refused.
    let megabytes = |count: u64| attachment(URL, count * 1024 * 1024);
    let error = megabytes(21).bytes(&http).await.unwrap_err();
    assert!(error.to_string().contains("20971520"), "{error}");
    assert_eq!(cdn.count(), 1);
    assert!(megabytes(18).bytes(&http).await.is_ok());
    // A raised cap accepts it.
    let bytes = attachment(URL, 3).bytes(&http).max_size(10).await.unwrap();
    assert_eq!(bytes.len(), 5);
}

/// A write to a pipe waits until someone reads it, as one to a slow disk
/// waits for the disk.
#[cfg(unix)]
#[tokio::test]
async fn a_slow_disk_does_not_stop_the_runtime() {
    use rda_base::time::Clock as _;
    use std::time::Duration;

    let clock = rda_rt::tokio::RealClock::new();
    let cdn = Cdn::new(200, b"hello");
    let http = client(&cdn);
    let path = std::env::temp_dir().join(format!("rda-pipe-{}", std::process::id()));
    let made = std::process::Command::new("mkfifo").arg(&path).status();
    assert!(made.unwrap().success());

    let start = clock.mono();
    let pipe = path.clone();
    let (_open, wait) = std::sync::mpsc::channel::<()>();
    let reader = std::thread::spawn(move || {
        // Nobody sends anything: this only waits.
        let _ = wait.recv_timeout(Duration::from_secs(2));
        std::fs::read(pipe).unwrap()
    });
    let save = attachment(URL, 5).save(&http, &path);
    let saving = tokio::spawn(async move { save.await });
    clock.sleep(Duration::from_millis(50)).await;
    let waited = clock.mono().saturating_duration_since(start);
    assert!(waited < Duration::from_secs(1), "stopped for {waited:?}");
    assert_eq!(saving.await.unwrap().unwrap(), 5);
    assert_eq!(reader.join().unwrap(), b"hello");
    std::fs::remove_file(&path).unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_saved_file_holds_the_bytes() {
    let cdn = Cdn::new(200, b"hello");
    let http = client(&cdn);
    let path = std::env::temp_dir().join(format!("rda-attachment-{}.txt", std::process::id()));

    let written = attachment(URL, 5).save(&http, &path).await.unwrap();
    assert_eq!(written, 5);
    assert_eq!(std::fs::read(&path).unwrap(), b"hello");
    std::fs::remove_file(&path).unwrap();

    let refused = attachment(URL, 5).save(&http, &path).max_size(1).await;
    assert!(refused.is_err());
    assert!(!path.exists(), "nothing is written for a refused download");
}

#[tokio::test(start_paused = true)]
async fn an_upload_of_an_attachment_keeps_its_details() {
    let cdn = Cdn::new(200, b"hello");
    let http = client(&cdn);
    // discord: developers/resources/message.mdx, "Attachment Flags"
    // (IS_SPOILER, 1 << 3).
    let mut json = br#"{"id": "2", "filename": "cat.png", "size": 5, "flags": 8,
        "description": "A cat", "url": "https://cdn.discordapp.com/attachments/1/2/cat.png",
        "proxy_url": "https://media.discordapp.net/attachments/1/2/cat.png"}"#
        .to_vec();
    let file: Attachment = rda_model::json::from_slice(&mut json).unwrap();

    let upload = file.to_upload(&http).await.unwrap();
    let expected = Upload::bytes("cat.png", &b"hello"[..])
        .description("A cat")
        .spoiler();
    assert_eq!(upload.name(), expected.name());
    assert_eq!(upload.len(), 5);
    assert_eq!(format!("{upload:?}"), format!("{expected:?}"));
}
