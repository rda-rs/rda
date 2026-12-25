//! Downloading attached files: [`AttachmentExt`].

use std::fmt;
use std::future::IntoFuture;

use rda_base::rt::BoxFuture;
use rda_http::builders::upload::Upload;
use rda_http::client::Http;
use rda_http::error::HttpError;
use rda_http::transport::TransportErrorKind;
use rda_model::message::{Attachment, MessageAttachment};

use super::AsHttp;
use crate::error::{Error, Result};

/// Methods on an attached file: an interaction's attachment option
/// ([`Attachment`]) or a message's attachment ([`MessageAttachment`]). In
/// the prelude.
///
/// The file is downloaded from Discord's CDN through the bot's HTTP
/// client, without the bot token (see [`Http::download`]). The download
/// refuses a body larger than the attachment's declared size unless
/// [`max_size`](DownloadAttachment::max_size) says otherwise, and the
/// client's transport reads at most its body limit (16 MiB by default)
/// in any case.
///
/// Attachment links expire: download a file soon after the bot received
/// it, or fetch the message again for a fresh link.
///
/// # Examples
///
/// ```no_run
/// # async fn run(ctx: rda::interaction::ctx::Ctx, file: rda::model::message::Attachment) -> rda::Result {
/// use rda::prelude::*;
///
/// let bytes = file.bytes(&ctx).max_size(1024 * 1024).await?;
/// ctx.reply(format!("{} has {} bytes.", file.filename, bytes.len())).await?;
/// # Ok(()) }
/// ```
///
/// Call these methods, but do not implement the trait: later versions add
/// methods to it.
pub trait AttachmentExt {
    /// Downloads the file; await the returned [`DownloadAttachment`] for
    /// its bytes.
    fn bytes(&self, via: &impl AsHttp) -> DownloadAttachment;

    /// Downloads the file and writes it to `path`, replacing a file that
    /// is there; await the returned [`DownloadAttachment`]. The file is
    /// written in one blocking call once the download is complete, so
    /// for large files on a busy runtime, prefer [`bytes`](Self::bytes)
    /// and an asynchronous write of your own. Not on `wasm32`, which has
    /// no file system.
    #[cfg(not(target_arch = "wasm32"))]
    fn save(&self, via: &impl AsHttp, path: impl AsRef<std::path::Path>) -> SaveAttachment;

    /// Downloads the file and makes an [`Upload`] of it, to send it on: for
    /// a message log, a transcript or a suggestion that shows the user's
    /// picture. It keeps the name, the description (alt text) and the
    /// spoiler mark.
    ///
    /// The file is in memory until it is sent. Sending it can fail where the
    /// upload limit is lower than where the file came from.
    ///
    /// # Errors
    ///
    /// Those of [`bytes`](Self::bytes).
    ///
    /// # Examples
    ///
    /// ```no_run
    /// # async fn run(ctx: rda::interaction::ctx::Ctx, log: rda::model::id::ChannelId, message: rda::model::message::Message) -> rda::Result {
    /// use rda::prelude::*;
    ///
    /// for file in &message.attachments {
    ///     let upload = file.to_upload(&ctx).await?;
    ///     log.send(&ctx, Reply::new().content("A deleted file:").file(upload)).await?;
    /// }
    /// # Ok(()) }
    /// ```
    fn to_upload(&self, via: &impl AsHttp) -> BoxFuture<'static, Result<Upload>>
    where
        Self: Clone + Into<Attachment>,
    {
        let file: Attachment = self.clone().into();
        let download = self.bytes(via);
        Box::pin(async move {
            let bytes = download.await?;
            let upload = Upload::bytes(&file.filename, bytes).spoiler_if(file.is_spoiler());
            Ok(match &file.description {
                Some(description) => upload.description(description.as_str()),
                None => upload,
            })
        })
    }
}

/// The link and declared size of an attachment type.
fn parts(url: &str, size: i64) -> (String, u64) {
    (url.to_owned(), u64::try_from(size).unwrap_or(0))
}

impl AttachmentExt for Attachment {
    fn bytes(&self, via: &impl AsHttp) -> DownloadAttachment {
        let (url, size) = parts(&self.url, self.size);
        DownloadAttachment::new(via.as_http().clone(), url, size)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn save(&self, via: &impl AsHttp, path: impl AsRef<std::path::Path>) -> SaveAttachment {
        SaveAttachment {
            download: self.bytes(via),
            path: path.as_ref().to_owned(),
        }
    }
}

impl AttachmentExt for MessageAttachment {
    fn bytes(&self, via: &impl AsHttp) -> DownloadAttachment {
        let (url, size) = parts(&self.url, self.size);
        DownloadAttachment::new(via.as_http().clone(), url, size)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn save(&self, via: &impl AsHttp, path: impl AsRef<std::path::Path>) -> SaveAttachment {
        SaveAttachment {
            download: self.bytes(via),
            path: path.as_ref().to_owned(),
        }
    }
}

/// A download from [`AttachmentExt::bytes`]; await it for the file's
/// bytes.
#[must_use = "nothing is downloaded until it is awaited"]
pub struct DownloadAttachment {
    http: Http,
    url: String,
    /// The size the attachment declares.
    declared: u64,
    max_size: u64,
}

impl DownloadAttachment {
    fn new(http: Http, url: String, size: u64) -> Self {
        Self {
            http,
            url,
            declared: size,
            max_size: size,
        }
    }

    /// The most bytes to accept; by default the attachment's declared
    /// size. A file larger than this is refused before anything is sent
    /// when its declared size says so, and otherwise once the body
    /// arrives.
    pub fn max_size(mut self, bytes: u64) -> Self {
        self.max_size = bytes;
        self
    }

    async fn run(self) -> Result<Vec<u8>> {
        let max = self.max_size;
        if self.declared > max {
            return Err(too_large(max));
        }
        match self.http.download(&self.url, max).await {
            Ok(body) => Ok(body.to_vec()),
            Err(HttpError::Transport { source, .. })
                if source.kind() == TransportErrorKind::BodyTooLarge =>
            {
                Err(too_large(max))
            }
            Err(error) => Err(error.into()),
        }
    }
}

/// The user error for a file larger than `max` bytes.
fn too_large(max: u64) -> Error {
    Error::user(format!(
        "The file is larger than {max} bytes, the most this download accepts."
    ))
}

impl fmt::Debug for DownloadAttachment {
    /// Leaves the link out: it carries a signature.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DownloadAttachment")
            .field("declared", &self.declared)
            .field("max_size", &self.max_size)
            .finish_non_exhaustive()
    }
}

impl IntoFuture for DownloadAttachment {
    type Output = Result<Vec<u8>>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Downloads the file.
    ///
    /// # Errors
    ///
    /// A user error when the file is larger than the
    /// [`max_size`](Self::max_size) (before anything is sent when the
    /// attachment's declared size already is, or when the transport's
    /// body limit is reached); an HTTP error when the link is not a
    /// Discord CDN link, the download fails, or the CDN answers with an
    /// error such as `404` for an expired link.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.run())
    }
}

/// A download to a file from [`AttachmentExt::save`]; await it to
/// download and write the file. Not on `wasm32`.
#[cfg(not(target_arch = "wasm32"))]
#[must_use = "nothing is downloaded until it is awaited"]
pub struct SaveAttachment {
    download: DownloadAttachment,
    path: std::path::PathBuf,
}

#[cfg(not(target_arch = "wasm32"))]
impl SaveAttachment {
    /// The most bytes to accept; see [`DownloadAttachment::max_size`].
    pub fn max_size(mut self, bytes: u64) -> Self {
        self.download = self.download.max_size(bytes);
        self
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl fmt::Debug for SaveAttachment {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SaveAttachment")
            .field("download", &self.download)
            .field("path", &self.path)
            .finish()
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl IntoFuture for SaveAttachment {
    type Output = Result<u64>;
    type IntoFuture = BoxFuture<'static, Self::Output>;

    /// Downloads the file and writes it; the result is the number of
    /// bytes written. Nothing is written when the download fails.
    ///
    /// # Errors
    ///
    /// As [`DownloadAttachment`]'s, and an internal error when the file
    /// cannot be written.
    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let Self { download, path } = self;
            let bytes = download.run().await?;
            // A slow disk must not hold up the other work of this thread.
            let writing = tokio::task::spawn_blocking(move || {
                let written = std::fs::write(&path, &bytes).map(|()| bytes.len());
                written.map_err(|error| (error.to_string(), path))
            });
            match writing.await {
                Ok(Ok(length)) => Ok(u64::try_from(length).unwrap_or(u64::MAX)),
                Ok(Err((error, path))) => Err(Error::internal(format!(
                    "cannot write the attachment to {}: {error}",
                    path.display()
                ))),
                Err(error) => Err(Error::internal(format!(
                    "writing the attachment was stopped: {error}"
                ))),
            }
        })
    }
}
