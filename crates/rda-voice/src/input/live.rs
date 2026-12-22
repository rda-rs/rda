//! Audio that arrives while it plays, such as radio streams.

use std::io::{self, Read};
use std::time::Duration;

use rda_base::time::Clock;
use rda_http::fetch::{FetchError, FetchStream, Fetcher};
use rda_rt::tokio::RealClock;
use symphonia::core::io::ReadOnlySource;
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use super::hls::{self, Stream};
use super::{Decoded, InputError};

/// The audio kept ahead of the decoder: 32 pieces of at most 16 KiB, about
/// half a minute of a usual station.
const PIECES: usize = 32;
pub(super) const PIECE: usize = 16 * 1024;
/// How often in a row a broken connection is made again before the stream
/// ends.
pub(super) const RECONNECTS: u32 = 3;
/// How long a connection must have lasted for its end not to count as one
/// more break in a row. A server that sends a little and breaks every time
/// would otherwise be asked again for ever.
const STEADY: Duration = Duration::from_secs(60);
/// How long the first audio may take to arrive, from the first request on.
const START: Duration = Duration::from_secs(15);

/// The connection's data for the decoder, which waits for it on a thread of
/// its own.
struct Reader {
    pieces: mpsc::Receiver<io::Result<Vec<u8>>>,
    piece: io::Cursor<Vec<u8>>,
}

impl Read for Reader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            let count = self.piece.read(buffer)?;
            if count > 0 || buffer.is_empty() {
                return Ok(count);
            }
            match self.pieces.blocking_recv() {
                Some(piece) => self.piece = io::Cursor::new(piece?),
                None => return Ok(0),
            }
        }
    }
}

/// Opens the stream at `url` and starts decoding it.
pub(super) async fn open(fetcher: &Fetcher, url: &str) -> Result<Decoded, InputError> {
    // Around all of it: a server that sends a byte now and then would
    // otherwise hold up the requests, each of which only limits the time
    // without data.
    tokio::select! {
        opened = connect(fetcher, url) => opened,
        () = RealClock::new().sleep(START) => {
            Err(InputError::new("the stream sent no audio in time"))
        }
    }
}

/// [`open`] without its time limit.
async fn connect(fetcher: &Fetcher, url: &str) -> Result<Decoded, InputError> {
    let failed = |error: FetchError| InputError::new(error.to_string());
    let mut stream = fetcher.open(url).await.map_err(failed)?;
    // Enough to tell a playlist from audio.
    let mut start = Vec::new();
    while start.len() < 16
        && let Some(piece) = stream.next().await.map_err(failed)?
    {
        start.extend_from_slice(&piece);
    }
    let (send, pieces) = mpsc::channel(PIECES);
    // Dropped with this future, it ends the download.
    let mut download = JoinSet::new();
    if hls::is_playlist(&start) {
        while let Some(piece) = stream.next().await.map_err(failed)? {
            start.extend_from_slice(&piece);
            if start.len() > hls::PLAYLIST {
                return Err(InputError::new("the stream's playlist is too large"));
            }
        }
        let list = Stream::open(fetcher.clone(), stream.url().to_owned(), &start).await?;
        download.spawn(list.receive(send));
    } else {
        download.spawn(receive(
            fetcher.clone(),
            url.to_owned(),
            start,
            stream,
            send,
        ));
    }
    let reader = Reader {
        pieces,
        piece: io::Cursor::default(),
    };
    let decoded =
        crate::queue::open(move || Decoded::live(Box::new(ReadOnlySource::new(reader)))).await?;
    // From here on it ends when the decoder drops the reader.
    download.detach_all();
    Ok(decoded)
}

/// Hands on what the server sends until it ends or nobody listens.
async fn receive(
    fetcher: Fetcher,
    url: String,
    start: Vec<u8>,
    mut stream: FetchStream,
    pieces: mpsc::Sender<io::Result<Vec<u8>>>,
) {
    let clock = RealClock::new();
    // A file would start from the beginning again.
    let attempts = if stream.content_length().is_none() {
        RECONNECTS
    } else {
        0
    };
    let mut left = attempts;
    let mut since = clock.mono();
    for piece in start.chunks(PIECE) {
        if pieces.send(Ok(piece.to_vec())).await.is_err() {
            return;
        }
    }
    loop {
        let next = tokio::select! {
            next = stream.next() => next,
            () = pieces.closed() => return,
        };
        let error = match next {
            Ok(Some(data)) => {
                for piece in data.chunks(PIECE) {
                    if pieces.send(Ok(piece.to_vec())).await.is_err() {
                        return;
                    }
                }
                continue;
            }
            Ok(None) => return,
            Err(error) => error,
        };
        // A station may run for weeks: only breaks in a row count.
        if clock.mono().saturating_duration_since(since) >= STEADY {
            left = attempts;
        }
        tracing::debug!(%error, left, "the connection of an audio stream broke");
        loop {
            if left == 0 {
                let _ = pieces.send(Err(io::Error::other(error.to_string()))).await;
                return;
            }
            left -= 1;
            tokio::select! {
                () = clock.sleep(Duration::from_secs(1)) => {}
                () = pieces.closed() => return,
            }
            if let Ok(again) = fetcher.open(&url).await {
                stream = again;
                since = clock.mono();
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::PcmSource;
    use super::*;

    /// Everything `source` plays, and the error at its end.
    fn play(mut source: Decoded) -> (Vec<f32>, Option<InputError>) {
        let (mut all, mut frame) = (Vec::new(), [0.0; 1_920]);
        loop {
            let late = source.underruns();
            match source.read(&mut frame) {
                Ok(0) => return (all, None),
                // Silence before the first sample or while it waits.
                Ok(_) if source.underruns() > late => std::thread::yield_now(),
                Ok(count) if all.is_empty() && frame[..count] == [0.0; 1_920][..count] => {
                    std::thread::yield_now();
                }
                Ok(count) => all.extend_from_slice(&frame[..count]),
                Err(error) => return (all, Some(error)),
            }
        }
    }

    /// `file` as a stream that arrives in small pieces.
    fn stream(file: &'static [u8], broken: bool) -> Decoded {
        let (send, pieces) = mpsc::channel(2);
        std::thread::spawn(move || {
            for piece in file.chunks(700) {
                if send.blocking_send(Ok(piece.to_vec())).is_err() {
                    return;
                }
            }
            if broken {
                let _ = send.blocking_send(Err(io::Error::other("the line is cut")));
            }
        });
        let reader = Reader {
            pieces,
            piece: io::Cursor::default(),
        };
        Decoded::live(Box::new(ReadOnlySource::new(reader))).unwrap()
    }

    #[test]
    fn a_stream_plays_what_the_file_would() {
        for (name, file) in [
            ("mp3", include_bytes!("testdata/tagged.mp3").as_slice()),
            ("aac", include_bytes!("testdata/tone.aac")),
        ] {
            let (streamed, error) = play(stream(file, false));
            assert_eq!(error, None, "{name}");
            let (whole, _) = play(Decoded::new(file).unwrap());
            assert!(streamed.len() > 90_000, "{name}: {}", streamed.len());
            assert!(streamed == whole, "{name}: the audio differs");
        }
    }

    #[test]
    fn a_stream_has_no_length_and_cannot_seek() {
        let mut source = stream(include_bytes!("testdata/tone.mp3"), false);
        assert_eq!(source.duration(), None);
        assert_eq!(
            PcmSource::seek(&mut source, Duration::ZERO),
            Err(super::super::SeekError::Unsupported)
        );
    }

    #[test]
    fn a_broken_connection_ends_the_track_with_the_reason() {
        let (samples, error) = play(stream(include_bytes!("testdata/tone.mp3"), true));
        assert!(samples.len() > 80_000, "{}", samples.len());
        let error = error.unwrap().to_string();
        assert!(error.contains("the line is cut"), "{error}");
    }

    #[tokio::test]
    async fn links_the_policy_forbids_are_refused() {
        let fetcher = Fetcher::new(rda_http::fetch::FetchPolicy::discord_cdn()).unwrap();
        let error = open(&fetcher, "https://radio.example.com/live").await;
        let error = error.unwrap_err().to_string();
        assert!(error.contains("radio.example.com"), "{error}");
    }
}
