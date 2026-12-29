//! [`S3Blobs`]: blobs in an S3 bucket, at Amazon or any service that speaks
//! its protocol.

use std::fmt;
use std::future::poll_fn;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use bytes::Bytes;
use rda_base::rt::BoxFuture;
use rda_base::time::{Clock, Wall, ms};
use rda_rt::crypto::sha256;
use rda_rt::proxy::NetworkProxy;
use rda_rt::tokio::RealClock;
use reqwest::{Method, Response, StatusCode, Url};

use super::{BlobInfo, BlobReader, BlobStore, BlobWriter, MAX_NAME_LEN, MAX_READ_LEN, check_name};
use crate::{StoreError, StoreErrorKind};

mod sign;
#[cfg(test)]
mod tests;
mod xml;

use sign::{Signed, Signer, encode, hex, parse_header_date, parse_list_date, timestamp};

// aws: AmazonS3/latest/userguide/qfacts.html, "Amazon S3 multipart upload
// limits": 10,000 parts of 5 MiB to 5 GiB, the last one of any size.
/// The most parts of one upload.
const MAX_PARTS: usize = 10_000;
/// The least and the most bytes of a part that is not the last.
const PART_LENGTHS: std::ops::RangeInclusive<u64> = 5 << 20..=5 << 30;
/// The length of a part unless told otherwise. All parts of an upload have
/// the same length but the last, as Cloudflare R2 demands.
const PART_LEN: usize = 8 * 1024 * 1024;

// aws: AmazonS3/latest/API/API_ListObjectsV2.html: up to 1,000 objects.
/// The most blobs of one answer to a list request.
const MAX_LIST: usize = 1000;

/// How often a request is sent before its error is returned, and how long
/// the first pause between two is. Each pause is four times the one before.
const ATTEMPTS: u32 = 4;
const FIRST_PAUSE: Duration = ms(200);

/// How long a connection may take, and how long the service may send nothing.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const SILENCE: Duration = Duration::from_secs(120);
/// The slowest upload that is waited for, in bytes per second.
const SLOWEST_UPLOAD: u64 = 64 * 1024;

/// The blob backend for S3: each blob is an object in a bucket, at Amazon S3
/// or at a service with the same protocol, such as Cloudflare R2, Backblaze
/// B2, Hetzner Object Storage or a MinIO server of your own (feature
/// `blob-s3`).
///
/// Use it when several machines need the same blobs, or when a machine's disk
/// does not outlive the bot, as in most containers. For one machine with a
/// disk, [`DirectoryBlobs`](super::DirectoryBlobs) needs no service.
///
/// Give the key access to one bucket, with the rights to read, write, delete
/// and list. Keep the bucket private: blobs such as transcripts are personal
/// data.
///
/// # Behaviour
///
/// - Objects are named like the blobs, after the [prefix](S3Builder::prefix).
///   Objects under the prefix whose keys are no valid blob names are not
///   listed.
/// - A blob of more than 8 MiB is uploaded in parts while it is written, so a
///   writer holds little of it in memory. A writer that is dropped deletes its
///   parts, in a task of their own. When the process ends first, they stay,
///   invisible but paid for:
///   set a rule in the bucket that ends incomplete uploads after a day
///   (`AbortIncompleteMultipartUpload`).
/// - [`BlobInfo::written_at`] is the service's time in whole seconds. For a
///   blob uploaded in parts, Amazon counts from when the upload began, other
///   services from when it ended.
/// - A request that fails for a passing reason is sent up to four times, with
///   pauses of up to about three seconds.
/// - [`info`](BlobStore::info) and [`delete`](BlobStore::delete) find nothing
///   when the bucket itself is missing; the other calls say so.
/// - A server that keeps objects as files, such as MinIO, may refuse a blob
///   `a/b` next to a blob `a`.
/// - Requests to an `https://` service go through the proxy of the
///   environment (`HTTPS_PROXY`, `NO_PROXY`), if there is one.
///
/// Cloning gives another handle to the same connections. It must be used
/// inside a tokio runtime.
///
/// # Examples
///
/// ```no_run
/// # async fn run() -> Result<(), rda_store::StoreError> {
/// use std::sync::Arc;
/// use rda_store::{Blobs, S3Blobs};
///
/// // Reads AWS_ACCESS_KEY_ID, AWS_SECRET_ACCESS_KEY and AWS_REGION.
/// let store = S3Blobs::from_env("my-bucket")?.prefix("bot/").build()?;
/// let blobs = Blobs::new(Arc::new(store));
/// blobs.put("transcripts/12.html", "<p>Hello</p>").await?;
/// # Ok(()) }
/// ```
///
/// Another service has an address of its own:
///
/// ```no_run
/// # fn run(key: String, secret: String) -> Result<(), rda_store::StoreError> {
/// use rda_store::S3Blobs;
///
/// let store = S3Blobs::builder("my-bucket", key, secret)
///     .endpoint("https://fsn1.your-objectstorage.com")
///     .region("fsn1")
///     .build()?;
/// # let _ = store; Ok(()) }
/// ```
#[derive(Clone)]
pub struct S3Blobs(Arc<Inner>);

struct Inner {
    client: reqwest::Client,
    clock: Arc<dyn Clock>,
    signer: Signer,
    session_token: Option<Box<str>>,
    /// Scheme and host, such as `https://bucket.s3.eu-central-1.amazonaws.com`.
    origin: Box<str>,
    /// The value of the `Host` header.
    host: Box<str>,
    /// `/bucket` when the bucket is in the path, and else empty.
    root: Box<str>,
    bucket: Box<str>,
    prefix: Box<str>,
    part_len: usize,
    first_pause: Duration,
}

/// One request, ready to be signed and sent any number of times.
struct Call {
    method: Method,
    /// Percent-encoded.
    path: String,
    query: String,
    body: Bytes,
    body_hash: String,
}

/// The settings of an [`S3Blobs`], made by [`S3Blobs::builder`] or
/// [`S3Blobs::from_env`].
#[derive(Clone)]
#[must_use]
pub struct S3Builder {
    bucket: String,
    access_key: String,
    secret_key: String,
    session_token: Option<String>,
    region: Option<String>,
    endpoint: Option<String>,
    prefix: String,
    part_size: usize,
    clock: Option<Arc<dyn Clock>>,
}

impl fmt::Debug for S3Builder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3Builder")
            .field("bucket", &self.bucket)
            .field("region", &self.region)
            .field("endpoint", &self.endpoint)
            .field("prefix", &self.prefix)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for S3Blobs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3Blobs")
            .field("bucket", &self.0.bucket)
            .field("prefix", &self.0.prefix)
            .finish_non_exhaustive()
    }
}

impl S3Builder {
    /// The region of the bucket, such as `eu-central-1`. Default:
    /// `us-east-1`. Other services have names of their own, or accept any;
    /// Cloudflare R2 wants `auto`.
    pub fn region(mut self, region: impl Into<String>) -> Self {
        self.region = Some(region.into());
        self
    }

    /// The address of the service, without the bucket, such as
    /// `https://<account>.r2.cloudflarestorage.com` or
    /// `http://localhost:9000`. Default: Amazon S3 in the
    /// [region](Self::region).
    ///
    /// The bucket becomes the first part of the path, which these services
    /// understand. Use `http://` only inside your own network: the key never
    /// goes over the connection, but everything you store does.
    pub fn endpoint(mut self, url: impl Into<String>) -> Self {
        self.endpoint = Some(url.into());
        self
    }

    /// The token that belongs to a temporary key (`AWS_SESSION_TOKEN`). The
    /// store cannot renew it: once it ends, every call fails, so a bot needs
    /// a key that lasts.
    pub fn session_token(mut self, token: impl Into<String>) -> Self {
        self.session_token = Some(token.into());
        self
    }

    /// What every key begins with, so the bucket can be used for other things
    /// too: with `bot/`, the blob `a.txt` is the object `bot/a.txt`. It
    /// follows the rules of a [name](check_name), and may end with `/`.
    pub fn prefix(mut self, prefix: impl Into<String>) -> Self {
        self.prefix = prefix.into();
        self
    }

    /// How many bytes a part of a large blob has, from 5 MiB to 5 GiB.
    /// Default: 8 MiB.
    ///
    /// A blob has at most 10,000 parts, so the default is enough for blobs of
    /// up to 78 GiB. Every writer holds one part in memory.
    pub fn part_size(mut self, bytes: usize) -> Self {
        self.part_size = bytes;
        self
    }

    /// The clock that signs the requests and measures the pauses between
    /// attempts. Default: the clock of the operating system.
    pub fn clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = Some(clock);
        self
    }

    /// The store. Sends nothing yet, so a wrong key shows with the first
    /// call.
    ///
    /// # Errors
    ///
    /// [`StoreError`] with [`Invalid`](crate::StoreErrorKind::Invalid) when
    /// the bucket, the endpoint, the region, the prefix, the part size or the
    /// key cannot be right, or when TLS cannot be set up (neither the feature `tls-aws-lc`
    /// nor `tls-ring` is on).
    pub fn build(self) -> Result<S3Blobs, StoreError> {
        let invalid = |problem: String| StoreError::invalid(format!("S3: {problem}"));
        let plain = |text: &str| {
            !text.is_empty()
                && text
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-._".contains(&byte))
        };
        if !plain(&self.bucket) || self.bucket.chars().all(|c| c == '.') {
            return Err(invalid(format!(
                "{:?} is no bucket name; give the name alone, without a URL",
                self.bucket
            )));
        }
        let region = self.region.unwrap_or_else(|| "us-east-1".to_owned());
        if !plain(&region) {
            return Err(invalid(format!("{region:?} is no region")));
        }
        let header = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_graphic());
        if !header(&self.access_key)
            || !header(&self.secret_key)
            || !self.session_token.as_deref().is_none_or(header)
        {
            return Err(invalid(
                "the access key, the secret key or the session token is empty or has a space or \
                 another character that no key has"
                    .to_owned(),
            ));
        }
        if !PART_LENGTHS.contains(&(self.part_size as u64)) {
            return Err(invalid(format!(
                "a part must have 5 MiB to 5 GiB, not {} bytes",
                self.part_size
            )));
        }
        if !self.prefix.is_empty() {
            let prefix = self.prefix.strip_suffix('/').unwrap_or(&self.prefix);
            check_name(prefix)?;
            // aws: AmazonS3/latest/userguide/object-keys.html: 1,024 bytes.
            if self.prefix.len() > 1024 - MAX_NAME_LEN {
                return Err(invalid("the prefix is over 512 bytes long".to_owned()));
            }
        }

        // A dot in the name would not fit the certificate of the service.
        let in_path = self.endpoint.is_some() || self.bucket.contains('.');
        let endpoint = self.endpoint.unwrap_or_else(|| {
            if in_path {
                format!("https://s3.{region}.amazonaws.com")
            } else {
                format!("https://{}.s3.{region}.amazonaws.com", self.bucket)
            }
        });
        let url = Url::parse(&endpoint).ok().filter(|url| {
            matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some_and(|host| !host.is_empty())
                && url.path() == "/"
                && url.query().is_none()
                && url.fragment().is_none()
                && url.username().is_empty()
                && url.password().is_none()
        });
        let Some(url) = url else {
            // Without the URL: somebody may have put the key into it.
            return Err(invalid(
                "the endpoint must be an address such as https://s3.example.com, without the \
                 bucket and without a path"
                    .to_owned(),
            ));
        };
        let host = match (url.host_str().unwrap_or_default(), url.port()) {
            (host, Some(port)) => format!("{host}:{port}"),
            (host, None) => host.to_owned(),
        };

        let tls = rda_rt::tls::client_config(&[b"http/1.1"])
            .map_err(|error| StoreError::invalid("S3: TLS cannot be set up").with_source(error))?;
        let mut client = reqwest::Client::builder()
            .tls_backend_preconfigured(tls)
            .connect_timeout(CONNECT_TIMEOUT)
            // A redirect would need a signature of its own.
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy();
        // An `http://` service is in the bot's own network.
        if url.scheme() == "https"
            && let Some(proxy) = network_proxy(&url)?
        {
            client = client.proxy(proxy);
        }
        let client = client.build().map_err(|error| {
            StoreError::invalid("S3: the HTTP client cannot be set up").with_source(error)
        })?;
        Ok(S3Blobs(Arc::new(Inner {
            client,
            clock: self.clock.unwrap_or_else(|| Arc::new(RealClock::new())),
            signer: Signer {
                access_key: self.access_key.into(),
                secret_key: self.secret_key.into(),
                region: region.into(),
            },
            session_token: self.session_token.map(Into::into),
            origin: format!("{}://{host}", url.scheme()).into(),
            host: host.into(),
            root: if in_path {
                format!("/{}", self.bucket).into()
            } else {
                "".into()
            },
            bucket: self.bucket.into(),
            prefix: self.prefix.into(),
            part_len: self.part_size,
            first_pause: FIRST_PAUSE,
        })))
    }
}

impl S3Blobs {
    /// A store in `bucket`, with the key `access_key` and its `secret_key`.
    pub fn builder(
        bucket: impl Into<String>,
        access_key: impl Into<String>,
        secret_key: impl Into<String>,
    ) -> S3Builder {
        S3Builder {
            bucket: bucket.into(),
            access_key: access_key.into(),
            secret_key: secret_key.into(),
            session_token: None,
            region: None,
            endpoint: None,
            prefix: String::new(),
            part_size: PART_LEN,
            clock: None,
        }
    }

    /// A store in `bucket`, with the key and the address in the variables that
    /// other tools for S3 read too:
    ///
    /// - `AWS_ACCESS_KEY_ID` and `AWS_SECRET_ACCESS_KEY`, both required;
    /// - `AWS_SESSION_TOKEN`;
    /// - `AWS_REGION`, or else `AWS_DEFAULT_REGION`;
    /// - `AWS_ENDPOINT_URL_S3`, or else `AWS_ENDPOINT_URL`.
    ///
    /// An empty variable counts as not set. Files such as `~/.aws/credentials`
    /// and the roles of a machine at Amazon are not read.
    ///
    /// # Errors
    ///
    /// [`StoreError`] with [`Invalid`](crate::StoreErrorKind::Invalid) naming
    /// the variable that is missing.
    pub fn from_env(bucket: impl Into<String>) -> Result<S3Builder, StoreError> {
        Self::from_variables(bucket.into(), |name| std::env::var(name).ok())
    }

    fn from_variables(
        bucket: String,
        variable: impl Fn(&str) -> Option<String>,
    ) -> Result<S3Builder, StoreError> {
        let read = |name: &str| {
            variable(name)
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        };
        let needed = |name: &str| {
            read(name).ok_or_else(|| {
                StoreError::invalid(format!(
                    "S3: the variable {name} is not set; it holds a part of the key for the bucket"
                ))
            })
        };
        let access_key = needed("AWS_ACCESS_KEY_ID")?;
        let secret_key = needed("AWS_SECRET_ACCESS_KEY")?;
        Ok(S3Builder {
            session_token: read("AWS_SESSION_TOKEN"),
            region: read("AWS_REGION").or_else(|| read("AWS_DEFAULT_REGION")),
            endpoint: read("AWS_ENDPOINT_URL_S3").or_else(|| read("AWS_ENDPOINT_URL")),
            ..Self::builder(bucket, access_key, secret_key)
        })
    }
}

impl Inner {
    /// A request for the blob `name`, or for the bucket without one.
    fn call(
        &self,
        method: Method,
        name: Option<&str>,
        query: &[(&str, &str)],
        body: Bytes,
    ) -> Call {
        let path = match name {
            Some(name) => {
                let key = encode(&format!("{}{name}", self.prefix), true);
                format!("{}/{key}", self.root)
            }
            None if self.root.is_empty() => "/".to_owned(),
            None => self.root.to_string(),
        };
        Call {
            method,
            path,
            query: sign::query(query),
            body_hash: hex(&sha256(&body)),
            body,
        }
    }

    /// Sends a request until it is answered, and returns the answer.
    ///
    /// None of the requests sent with it does harm when it arrives twice; a
    /// second `CreateMultipartUpload` leaves an upload without parts.
    ///
    /// # Errors
    ///
    /// As [`attempt`](Self::attempt), after the last of them.
    async fn send(
        &self,
        method: Method,
        name: Option<&str>,
        query: &[(&str, &str)],
        body: Bytes,
    ) -> Result<Response, StoreError> {
        let call = self.call(method, name, query, body);
        let mut attempts = 1;
        loop {
            match self.attempt(&call).await {
                Err(error) if self.goes_on(&error, attempts).await => attempts += 1,
                result => return result,
            }
        }
    }

    /// Whether to try again after attempt number `attempts` failed with
    /// `error`. Waits before it says yes.
    async fn goes_on(&self, error: &StoreError, attempts: u32) -> bool {
        if error.kind() != StoreErrorKind::Unavailable || attempts >= ATTEMPTS {
            return false;
        }
        self.clock
            .sleep(self.first_pause * 4_u32.pow(attempts - 1))
            .await;
        true
    }

    /// Sends `call` once.
    ///
    /// # Errors
    ///
    /// `Unavailable` when the service cannot be reached or has a passing
    /// problem, and `Invalid` for an answer with the status 400. Any other
    /// answer is returned as it is.
    async fn attempt(&self, call: &Call) -> Result<Response, StoreError> {
        let time = timestamp(self.clock.wall());
        let mut headers = vec![
            ("host", &*self.host),
            ("x-amz-content-sha256", &*call.body_hash),
            ("x-amz-date", &*time),
        ];
        if let Some(token) = &self.session_token {
            headers.push(("x-amz-security-token", token));
        }
        let authorization = self.signer.authorization(
            &Signed {
                method: call.method.as_str(),
                path: &call.path,
                query: &call.query,
                headers: &headers,
                body_hash: &call.body_hash,
            },
            &time,
        );
        let mark = if call.query.is_empty() { "" } else { "?" };
        let url = format!("{}{}{mark}{}", self.origin, call.path, call.query);
        let mut request = self.client.request(call.method.clone(), url);
        // The client writes `host` from the URL, which is the same.
        for (name, value) in &headers[1..] {
            request = request.header(*name, *value);
        }
        request = request.header("authorization", authorization);
        let length = call.body.len() as u64;
        if matches!(call.method, Method::PUT | Method::POST) {
            // The client leaves the length of an empty body out, which S3
            // refuses.
            request = request
                .header("content-length", length)
                .body(call.body.clone());
        }
        let limit = SILENCE + Duration::from_secs(length / SLOWEST_UPLOAD);
        let response = self
            .within(limit, request.send())
            .await?
            .map_err(|error| unreachable_service().with_source(error.without_url()))?;
        // A stalled upload is told with the status 400, too.
        if is_passing(response.status()) || response.status() == StatusCode::BAD_REQUEST {
            return Err(self.refused(response).await);
        }
        Ok(response)
    }

    /// The result of `work`, or an error when it takes longer than `limit`.
    async fn within<T>(
        &self,
        limit: Duration,
        work: impl Future<Output = T>,
    ) -> Result<T, StoreError> {
        let mut work = pin!(work);
        let mut time_is_up = self.clock.sleep(limit);
        poll_fn(|cx| match work.as_mut().poll(cx) {
            Poll::Ready(result) => Poll::Ready(Ok(result)),
            Poll::Pending => Pin::new(&mut time_is_up).poll(cx).map(|()| {
                Err(StoreError::unavailable(
                    "S3: the service took too long to answer",
                ))
            }),
        })
        .await
    }

    /// The text of an answer, which is short.
    async fn text(&self, response: Response) -> Result<String, StoreError> {
        self.within(SILENCE, response.text())
            .await?
            .map_err(cut_off)
    }

    /// The first `response` with a status of success, or the error in it.
    async fn accepted(&self, response: Response) -> Result<Response, StoreError> {
        if response.status().is_success() {
            return Ok(response);
        }
        Err(self.refused(response).await)
    }

    /// What `response` says went wrong.
    async fn refused(&self, response: Response) -> StoreError {
        let status = response.status();
        let region = response
            .headers()
            .get("x-amz-bucket-region")
            .and_then(|region| region.to_str().ok())
            .filter(|region| **region != *self.signer.region)
            .map(str::to_owned);
        // The answer to a HEAD request has no text.
        let body = self.text(response).await.unwrap_or_default();
        self.explain(status, region.as_deref(), &body)
    }

    // aws: AmazonS3/latest/API/ErrorResponses.html, "List of error codes".
    fn explain(&self, status: StatusCode, region: Option<&str>, body: &str) -> StoreError {
        let code = xml::element(body, "Code").unwrap_or_default();
        let advice = match (code, status.as_u16()) {
            _ if region.is_some() => {
                let region = region.unwrap_or_default();
                format!("the bucket is in the region {region}; set that one")
            }
            ("InvalidAccessKeyId", _) => "the access key does not exist".to_owned(),
            ("SignatureDoesNotMatch", _) => "the secret key is not that of the access key".into(),
            ("ExpiredToken" | "InvalidToken", _) => {
                "the session token is not valid (any more)".into()
            }
            ("RequestTimeTooSkewed", _) => {
                "the clock of this machine is wrong by more than 15 minutes".to_owned()
            }
            ("NoSuchBucket", _) => format!("there is no bucket {:?}", &*self.bucket),
            (_, 403) => format!(
                "the key may not do this in the bucket {:?}; give it the rights to read, write, \
                 delete and list",
                &*self.bucket
            ),
            (_, 301 | 307) => "the bucket is at another address or in another region".to_owned(),
            _ => xml::element(body, "Message")
                .map(|message| xml::unescape(message).into_owned())
                .unwrap_or_else(|| "the service refused the request".to_owned()),
        };
        let space = if code.is_empty() { "" } else { " " };
        let message = format!("S3: {advice} (status {}{space}{code})", status.as_u16());
        if is_passing(status) || code == "RequestTimeout" {
            StoreError::unavailable(message)
        } else {
            StoreError::invalid(message)
        }
    }

    /// What the headers of `response` say about the blob `name`.
    fn info(name: &str, response: &Response) -> Result<BlobInfo, StoreError> {
        let header = |name: &str| response.headers().get(name)?.to_str().ok();
        let size = header("content-length").and_then(|size| size.parse().ok());
        let written_at = header("last-modified").and_then(parse_header_date);
        match (size, written_at) {
            (Some(size), Some(written_at)) => Ok(BlobInfo::new(name, size, written_at)),
            _ => Err(StoreError::corrupt(
                "S3: the answer does not say the size or the time of the blob",
            )),
        }
    }

    /// The time in the `Date` header of `response`.
    fn date(response: &Response) -> Result<Wall, StoreError> {
        response
            .headers()
            .get("date")
            .and_then(|date| parse_header_date(date.to_str().ok()?))
            .ok_or_else(|| StoreError::corrupt("S3: the answer does not say the time"))
    }

    /// Deletes the parts of an upload that will not be completed.
    async fn abort(&self, name: &str, upload: &str) {
        let query = [("uploadId", upload)];
        let sent = self
            .send(Method::DELETE, Some(name), &query, Bytes::new())
            .await;
        let failed = match sent {
            Ok(response) if response.status().is_success() => return,
            // Nothing is left of it.
            Ok(response) if response.status() == StatusCode::NOT_FOUND => return,
            Ok(response) => self.refused(response).await,
            Err(error) => error,
        };
        tracing::warn!(
            error = %failed,
            "the parts of an unfinished S3 upload could not be deleted; a rule in the bucket \
             that ends incomplete uploads removes them"
        );
    }
}

/// The proxy of the environment for connections to the service at `url`.
fn network_proxy(url: &Url) -> Result<Option<reqwest::Proxy>, StoreError> {
    let no_proxy = |problem: &dyn fmt::Display| {
        StoreError::invalid(format!("S3: the network proxy cannot be used: {problem}"))
    };
    let proxy = NetworkProxy::from_env();
    let host = url.host_str().unwrap_or_default();
    let port = url.port_or_known_default().unwrap_or(443);
    let server = proxy.server_for(host, port);
    let Some(server) = server.map_err(|error| no_proxy(&error))? else {
        return Ok(None);
    };
    // SOCKS has no headers, so its login is a part of the URL.
    let address: Url = server
        .client_url()
        .parse()
        .map_err(|_| no_proxy(&"its address is not a valid URL"))?;
    let tunnel = reqwest::Proxy::all(address).map_err(|error| no_proxy(&error))?;
    let Some(login) = server.authorization() else {
        return Ok(Some(tunnel));
    };
    let mut login: reqwest::header::HeaderValue = login
        .parse()
        .map_err(|_| no_proxy(&"its login does not fit into a header"))?;
    login.set_sensitive(true);
    Ok(Some(tunnel.custom_http_auth(login)))
}

/// Whether another attempt may go better.
fn is_passing(status: StatusCode) -> bool {
    status.is_server_error()
        || matches!(
            status,
            StatusCode::TOO_MANY_REQUESTS | StatusCode::REQUEST_TIMEOUT
        )
}

impl BlobStore for S3Blobs {
    fn now(&self) -> BoxFuture<'_, Result<Wall, StoreError>> {
        Box::pin(async move {
            // Every answer has the time, also one that says no.
            let sent = self.0.send(Method::HEAD, None, &[], Bytes::new()).await?;
            Inner::date(&sent)
        })
    }

    fn create<'a>(
        &'a self,
        name: &'a str,
    ) -> BoxFuture<'a, Result<Box<dyn BlobWriter>, StoreError>> {
        Box::pin(async move {
            check_name(name)?;
            Ok(Box::new(Writer {
                store: Arc::clone(&self.0),
                name: name.into(),
                size: 0,
                buffer: Vec::new(),
                upload: None,
                broken: false,
            }) as Box<dyn BlobWriter>)
        })
    }

    fn open<'a>(
        &'a self,
        name: &'a str,
    ) -> BoxFuture<'a, Result<Option<Box<dyn BlobReader>>, StoreError>> {
        Box::pin(async move {
            check_name(name)?;
            let response = self
                .0
                .send(Method::GET, Some(name), &[], Bytes::new())
                .await?;
            if response.status() == StatusCode::NOT_FOUND {
                let error = self.0.refused(response).await;
                // The bucket itself may be missing.
                return if error.message().contains("NoSuchBucket") {
                    Err(error)
                } else {
                    Ok(None)
                };
            }
            let response = self.0.accepted(response).await?;
            let info = Inner::info(name, &response)?;
            Ok(Some(Box::new(Reader {
                store: Arc::clone(&self.0),
                left: info.size,
                info,
                response,
                piece: Bytes::new(),
                broken: false,
            }) as Box<dyn BlobReader>))
        })
    }

    fn info<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<Option<BlobInfo>, StoreError>> {
        Box::pin(async move {
            check_name(name)?;
            let response = self
                .0
                .send(Method::HEAD, Some(name), &[], Bytes::new())
                .await?;
            if response.status() == StatusCode::NOT_FOUND {
                return Ok(None);
            }
            let response = self.0.accepted(response).await?;
            Inner::info(name, &response).map(Some)
        })
    }

    fn list<'a>(
        &'a self,
        prefix: &'a str,
        after: Option<&'a str>,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<BlobInfo>, StoreError>> {
        Box::pin(async move {
            let all = format!("{}{prefix}", self.0.prefix);
            let mut after = after.map(|after| format!("{}{after}", self.0.prefix));
            let mut found = Vec::new();
            let mut skipped = false;
            while found.len() < limit {
                // Once there are keys that are no names, whole pages, so that
                // many of them do not take a request each.
                let count = if skipped {
                    MAX_LIST
                } else {
                    (limit - found.len()).min(MAX_LIST)
                };
                let count = count.to_string();
                let mut query = vec![("list-type", "2"), ("prefix", &all), ("max-keys", &count)];
                if let Some(after) = &after {
                    query.push(("start-after", after));
                }
                let response = self.0.send(Method::GET, None, &query, Bytes::new()).await?;
                let response = self.0.accepted(response).await?;
                let page = self.0.text(response).await?;
                let mut last = None;
                for object in xml::elements(&page, "Contents") {
                    let (key, blob) = self.listed(object)?;
                    skipped |= blob.is_none();
                    found.extend(blob);
                    last = Some(key);
                }
                // Without a key there is nothing to go on from.
                if last.is_none() || xml::element(&page, "IsTruncated") != Some("true") {
                    break;
                }
                after = last;
            }
            found.truncate(limit);
            Ok(found)
        })
    }

    fn delete<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<bool, StoreError>> {
        Box::pin(async move {
            // Deleting an object that is not there succeeds, too.
            if self.info(name).await?.is_none() {
                return Ok(false);
            }
            let response = self
                .0
                .send(Method::DELETE, Some(name), &[], Bytes::new())
                .await?;
            if response.status() != StatusCode::NOT_FOUND {
                self.0.accepted(response).await?;
            }
            Ok(true)
        })
    }
}

impl S3Blobs {
    /// The key of one entry of a listing, and the blob unless the key is no
    /// blob name.
    fn listed(&self, object: &str) -> Result<(String, Option<BlobInfo>), StoreError> {
        let text = |tag| xml::element(object, tag).map(xml::unescape);
        let key = text("Key").map(|key| key.into_owned());
        let size = text("Size").and_then(|size| size.trim().parse().ok());
        let written_at = text("LastModified").and_then(|date| parse_list_date(&date));
        let (Some(key), Some(size), Some(written_at)) = (key, size, written_at) else {
            return Err(StoreError::corrupt(
                "S3: a listing lacks the key, the size or the time of an object",
            ));
        };
        let blob = key
            .strip_prefix(&*self.0.prefix)
            .filter(|name| check_name(name).is_ok())
            .map(|name| BlobInfo::new(name, size, written_at));
        Ok((key, blob))
    }
}

fn unreachable_service() -> StoreError {
    StoreError::unavailable("S3: the service cannot be reached")
}

/// The connection broke in the middle of an answer.
fn cut_off(error: reqwest::Error) -> StoreError {
    StoreError::unavailable("S3: the connection broke while the answer came")
        .with_source(error.without_url())
}

/// An upload in parts.
struct Upload {
    id: Box<str>,
    /// When it began, which Amazon keeps as the time of the object.
    began: Wall,
    /// The `ETag` of each part, which completing the upload asks for.
    parts: Vec<Box<str>>,
}

struct Writer {
    store: Arc<Inner>,
    name: Box<str>,
    size: u64,
    /// What is not uploaded yet: less than a part.
    buffer: Vec<u8>,
    /// `None` until there is more than one part.
    upload: Option<Upload>,
    /// Whether a call failed or was dropped, so what is stored is not known.
    broken: bool,
}

impl Writer {
    fn check(&self) -> Result<(), StoreError> {
        if self.broken {
            return Err(StoreError::invalid(
                "S3: an earlier write of this blob failed or was dropped; start again",
            ));
        }
        Ok(())
    }

    // aws: AmazonS3/latest/API/API_CreateMultipartUpload.html and
    // API_UploadPart.html.
    async fn upload_part(&mut self, bytes: Bytes) -> Result<(), StoreError> {
        let store = Arc::clone(&self.store);
        let name = Some(&*self.name);
        let upload = match &mut self.upload {
            Some(upload) => upload,
            none => {
                let sent = store
                    .send(Method::POST, name, &[("uploads", "")], Bytes::new())
                    .await?;
                let sent = store.accepted(sent).await?;
                let began = Inner::date(&sent)?;
                let answer = store.text(sent).await?;
                let id = xml::element(&answer, "UploadId").ok_or_else(|| {
                    StoreError::corrupt("S3: the answer has no ID for the upload")
                })?;
                none.insert(Upload {
                    id: xml::unescape(id).into(),
                    began,
                    parts: Vec::new(),
                })
            }
        };
        if upload.parts.len() == MAX_PARTS {
            return Err(StoreError::invalid(
                "S3: the blob is too large for 10,000 parts; set a larger `S3Builder::part_size`",
            ));
        }
        let number = (upload.parts.len() + 1).to_string();
        let query = [("partNumber", &*number), ("uploadId", &*upload.id)];
        let sent = store.send(Method::PUT, name, &query, bytes).await?;
        let sent = store.accepted(sent).await?;
        let tag = sent.headers().get("etag").and_then(|tag| tag.to_str().ok());
        let tag = tag.ok_or_else(|| StoreError::corrupt("S3: a part has no ETag"))?;
        upload.parts.push(tag.into());
        Ok(())
    }

    /// Joins the parts to the blob.
    // aws: AmazonS3/latest/API/API_CompleteMultipartUpload.html.
    async fn complete(&self, upload: &Upload) -> Result<(), StoreError> {
        let mut body = String::from(
            "<CompleteMultipartUpload xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">",
        );
        for (index, tag) in upload.parts.iter().enumerate() {
            body.push_str(&format!(
                "<Part><PartNumber>{}</PartNumber><ETag>{}</ETag></Part>",
                index + 1,
                xml::escape(tag)
            ));
        }
        body.push_str("</CompleteMultipartUpload>");
        let query = [("uploadId", &*upload.id)];
        let store = &self.store;
        let call = store.call(Method::POST, Some(&self.name), &query, body.into());
        let mut attempts = 1;
        loop {
            let error = match self.try_complete(&call).await {
                Ok(()) => return Ok(()),
                Err(error) => error,
            };
            // The attempt before may have done it although its answer got lost.
            if attempts > 1 && error.message().contains("NoSuchUpload") {
                return self.is_there(upload).await;
            }
            if !store.goes_on(&error, attempts).await {
                return Err(error);
            }
            attempts += 1;
        }
    }

    async fn try_complete(&self, call: &Call) -> Result<(), StoreError> {
        let store = &self.store;
        let sent = store.attempt(call).await?;
        let sent = store.accepted(sent).await?;
        // The status comes before the parts are joined, so an error can still
        // follow it.
        let answer = store.text(sent).await?;
        if xml::element(&answer, "Code").is_some() {
            let status = StatusCode::INTERNAL_SERVER_ERROR;
            return Err(store.explain(status, None, &answer));
        }
        Ok(())
    }

    /// Whether the blob of `upload` is stored, told by its size and time.
    /// Another blob of the same name and size, written meanwhile, passes too;
    /// this one then was there before it or was replaced by it.
    async fn is_there(&self, upload: &Upload) -> Result<(), StoreError> {
        let store = S3Blobs(Arc::clone(&self.store));
        match store.info(&self.name).await? {
            Some(info) if info.size == self.size && info.written_at >= upload.began => Ok(()),
            _ => Err(StoreError::unavailable(
                "S3: the upload is gone, and the blob is not there; write it again",
            )),
        }
    }
}

impl BlobWriter for Writer {
    fn write(&mut self, bytes: Vec<u8>) -> BoxFuture<'_, Result<(), StoreError>> {
        Box::pin(async move {
            self.check()?;
            self.broken = true;
            self.size += bytes.len() as u64;
            let part_len = self.store.part_len;
            let mut bytes = Bytes::from(bytes);
            // A full part waits for the next byte: a blob that ends with it
            // needs no upload in parts.
            while self.buffer.len() + bytes.len() > part_len {
                let missing = bytes.split_to(part_len - self.buffer.len());
                let part = if self.buffer.is_empty() {
                    missing
                } else {
                    self.buffer.extend_from_slice(&missing);
                    std::mem::take(&mut self.buffer).into()
                };
                self.upload_part(part).await?;
            }
            if self.buffer.is_empty() {
                self.buffer = bytes.into();
            } else {
                self.buffer.extend_from_slice(&bytes);
            }
            self.broken = false;
            Ok(())
        })
    }

    fn finish(mut self: Box<Self>) -> BoxFuture<'static, Result<BlobInfo, StoreError>> {
        Box::pin(async move {
            self.check()?;
            let rest = Bytes::from(std::mem::take(&mut self.buffer));
            if self.upload.is_some() {
                self.upload_part(rest).await?;
            } else {
                let sent = self
                    .store
                    .send(Method::PUT, Some(&self.name), &[], rest)
                    .await?;
                let written_at = Inner::date(&self.store.accepted(sent).await?)?;
                return Ok(BlobInfo::new(&*self.name, self.size, written_at));
            }
            // Until the parts are joined the writer keeps the upload, so that
            // dropping this future deletes them.
            if let Some(upload) = &self.upload {
                self.complete(upload).await?;
            }
            let began = self.upload.take().map(|upload| upload.began);
            let written_at = began.unwrap_or(Wall::from_unix_millis(0));
            Ok(BlobInfo::new(&*self.name, self.size, written_at))
        })
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        let Some(upload) = self.upload.take() else {
            return;
        };
        // Without a runtime the program is ending; the rule in the bucket
        // removes the parts then.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let (store, name) = (Arc::clone(&self.store), std::mem::take(&mut self.name));
        runtime.spawn(async move { store.abort(&name, &upload.id).await });
    }
}

struct Reader {
    store: Arc<Inner>,
    info: BlobInfo,
    response: Response,
    /// The bytes that are still to come.
    left: u64,
    /// The rest of what came last.
    piece: Bytes,
    broken: bool,
}

impl BlobReader for Reader {
    fn info(&self) -> &BlobInfo {
        &self.info
    }

    fn read(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, StoreError>> {
        Box::pin(async move {
            if self.broken {
                return Err(StoreError::invalid(
                    "S3: an earlier read of this blob failed or was dropped; open it again",
                ));
            }
            self.broken = true;
            while self.piece.is_empty() {
                match self
                    .store
                    .within(SILENCE, self.response.chunk())
                    .await?
                    .map_err(cut_off)?
                {
                    Some(piece) => self.piece = piece,
                    None if self.left == 0 => {
                        self.broken = false;
                        return Ok(None);
                    }
                    None => {
                        return Err(StoreError::corrupt(
                            "S3: the blob ended before the size it has",
                        ));
                    }
                }
            }
            let length = self.piece.len().min(MAX_READ_LEN);
            let piece = self.piece.split_to(length);
            self.left = self.left.saturating_sub(length as u64);
            self.broken = false;
            Ok(Some(piece.into()))
        })
    }
}
